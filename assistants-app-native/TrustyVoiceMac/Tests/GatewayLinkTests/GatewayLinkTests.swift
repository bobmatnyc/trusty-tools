import ConversationTester
import CryptoKit
import Foundation
import LocalAuthentication
import os
import Security
import Testing
import TrustyVoiceKit
@testable import GatewayLink

/// The app against a gateway that is played in this process, with a Keychain in memory and no Touch ID.
@MainActor private final class Rig {
    let mac = FakeMac()
    let keychain = FakeKeychain()
    let gateway: PairedGateway

    init(refusal: (any Error)? = nil) {
        let asked = Counter()
        counter = asked
        gateway = PairedGateway(link: AssistantLink(store: keychain.store, authorize: { _ in
            asked.value += 1
            if let refusal { throw refusal }
        }, configuration: FakeMac.configuration, pollPause: .milliseconds(1), surface: PairedGateway.surface))
        mac[FakeMac.turnPath] = receipt(#","spoken":true"#)
    }

    let ticket = MarinTicket(MarinConversation(id: "0123456789abcdef0123456789abcdef", idleSeconds: 600))

    private let counter: Counter
    var touches: Int { counter.value }
    @MainActor private final class Counter { var value = 0 }

    static func ready() async throws -> Rig {
        let rig = Rig()
        await rig.pair()
        try #require(rig.gateway.state == .ready)
        return rig
    }

    func pair() async {
        gateway.read(code: mac.code())
        await gateway.pair(with: mac.host)
    }

    /// The whole of one turn: each state of the answer, and the failure.
    func turn(_ text: String = "What time is it?", in conversation: (any AssistantTurn)? = nil) async -> (grown: [String], problem: LinkProblem?) {
        let conversation: any AssistantTurn = conversation ?? GatewayConversation(gateway, guardedBy: .server)
        var grown: [String] = []
        do {
            for try await answer in conversation.reply(to: text) { grown.append(answer) }
            return (grown, nil)
        } catch { return (grown, error as? LinkProblem) }
    }

    /// A new conversation, or why there is none.
    func open() async -> (conversation: GatewayConversation?, refusal: SpokenTurnRefusal?) {
        do { return (try await gateway.openConversation() as? GatewayConversation, nil) } catch {
            if let refusal = error as? SpokenTurnRefusal { return (nil, refusal) }
            Issue.record(error)
            return (nil, nil)
        }
    }

    /// The whole sound of one part, or its failure.
    func sound(_ text: String = "It is noon.") async -> (samples: [Float], error: (any Error)?) {
        var samples: [Float] = []
        do {
            for try await part in gateway.voice(in: ticket).audio(for: text) { samples += part }
            return (samples, nil)
        } catch { return (samples, error) }
    }
}

/// Lets the main actor work until `ready`. The suites have a time limit.
@MainActor private func until(_ ready: @MainActor () -> Bool) async throws {
    while !ready() {
        try Task.checkCancellation()
        try await Task.sleep(for: .milliseconds(1))
    }
}

/// The answer to a turn, with `end` as its last fields.
private func receipt(_ end: String) -> FakeMac.Reply {
    .json(200, #"{"turn_id":"TURN","attachments":[],"thread":{"id":"\#(FakeMac.thread)"}\#(end)}"#)
}

private func chunk(_ text: String) -> String { "event: chunk\ndata: {\"text\": \"\(text)\"}\n\n" }

@MainActor @Suite(.timeLimit(.minutes(1)))
struct GatewayPairingTests {
    @Test func aLinkAloneDoesNothing() async {
        let rig = Rig()
        #expect(rig.gateway.state == .unpaired)
        rig.gateway.read(code: " \(rig.mac.code())\n")
        #expect(rig.gateway.state == .offered(address: rig.mac.host))
        await rig.gateway.pair(with: "other.invalid")
        #expect(rig.gateway.state == .offered(address: rig.mac.host), "only the address that was shown can be confirmed")
        #expect(rig.touches == 0)
        #expect(rig.keychain.mac == nil)
        #expect(rig.mac.requests.isEmpty)
        rig.gateway.dropOffer()
        #expect(rig.gateway.state == .unpaired)
    }

    @Test(arguments: ["", "hello", "trustypair://pair?origin=http://a.invalid&token=abcdefghijklmnopqrstuv"])
    func aWrongLinkIsNamed(code: String) {
        let rig = Rig()
        rig.gateway.read(code: code)
        #expect(rig.gateway.state == .unpaired)
        #expect(rig.gateway.problem == LinkProblem(LinkError.notAPairingCode))
    }

    @Test func pairingShowsTheCharactersAndWaitsForTheApproval() async throws {
        let rig = Rig()
        rig.mac["/mobile/enroll"] = .json(202, #"{"pending":"true"}"#)
        let pairing = Task { await rig.pair() }
        try await until { rig.mac.count("/mobile/enroll") > 1 }
        let characters = try #require(rig.keychain.mac?.fingerprint)
        #expect(rig.gateway.state == .approving(characters: characters))
        rig.mac["/mobile/enroll"] = .json(200, #"{"identity":"mac"}"#)
        await pairing.value
        #expect(rig.gateway.state == .ready)
        #expect(rig.gateway.address == rig.mac.host)
        #expect(rig.keychain.mac?.pendingToken == nil, "the link is not kept")
        #expect(rig.touches == 1)
    }

    @Test func aRefusedCodeIsForgottenAndNotRepeatedInTheText() async throws {
        let rig = Rig()
        rig.mac["/mobile/enroll"] = .json(403, "{}")
        await rig.pair()
        #expect(rig.gateway.state == .unpaired)
        #expect(rig.keychain.mac == nil)
        let problem = try #require(rig.gateway.problem)
        #expect(problem == LinkProblem(LinkError.codeRefused))
        #expect(!problem.message.contains(String(repeating: "b", count: 8)))
    }

    @Test func withoutTouchIDNothingIsMadeOrSent() async {
        let rig = Rig(refusal: LinkError.noBiometrics)
        await rig.pair()
        #expect(rig.gateway.state == .unpaired)
        #expect(rig.gateway.problem?.message == PairingText.noTouchID)
        #expect(rig.keychain.mac == nil)
        #expect(rig.mac.requests.isEmpty)
    }

    @Test func aCancelledTouchIDIsNamed() async {
        let rig = Rig(refusal: LAError(.userCancel))
        await rig.pair()
        #expect(rig.gateway.problem == LinkProblem(LinkError.unlockCancelled))
        #expect(rig.keychain.mac == nil)
    }

    @Test func eachSessionNeedsTouchIDAndARevokedAppIsTold() async throws {
        let rig = try await Rig.ready()
        rig.gateway.lock()
        #expect(rig.gateway.state == .locked)
        await rig.gateway.unlock()
        #expect(rig.gateway.state == .ready)
        #expect(rig.touches == 2)
        rig.gateway.lock()
        rig.mac["/mobile/challenge"] = .json(403, "{}")
        await rig.gateway.unlock()
        #expect(rig.gateway.state == .revoked)
        #expect(rig.keychain.mac != nil, "only the user removes a pairing")
    }

    @Test func unpairingRemovesTheItemAndTellsTheGatewayNothing() async throws {
        let rig = try await Rig.ready()
        let requests = rig.mac.requests.count
        rig.keychain.fail(true)
        rig.gateway.unpair()
        #expect(rig.gateway.problem == LinkProblem(LinkError.storage))
        #expect(rig.keychain.mac != nil)
        rig.keychain.fail(false)
        rig.gateway.unpair()
        #expect(rig.gateway.state == .unpaired)
        #expect(rig.gateway.address == nil)
        #expect(rig.keychain.mac == nil)
        #expect(rig.mac.requests.count == requests)
    }

    /// The name of a real pairing, and the other one that a build with TEST_KEYS uses. It reads no Keychain.
    @Test func thePairingHasAKeychainNameOfThisApp() {
        let real = LocalIdentifiers.service("mobile-pairing")
        #expect(real == "io.trusty.voice.mac.mobile-pairing")
        let tested = PairedMac.item[kSecAttrService as String] as? String
        #expect(tested == "io.trusty.voice.mac.mobile-pairing.tests")
        #expect(tested != real)
    }

    @Test func theTextsNameTheAccessAndTheWayBack() {
        for part in ["the same access as your iPhone", "every saved chat of every assistant", "Marin", "Touch ID"] { #expect(PairingText.access.contains(part)) }
        for part in ["Paired Devices", "Revoke", "only the key of Trusty Voice"] { #expect(PairingText.revoke.contains(part)) }
    }
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct GatewayTurnTests {
    @Test func aTurnIsPostedOnceAsTextFromTheMac() async throws {
        let rig = try await Rig.ready()
        #expect(await rig.turn().grown == ["It is noon."])
        #expect(await rig.turn("And now?").problem == nil)
        #expect(rig.mac.count("/api/assistants/izzie/threads") == 1, "one new chat")
        let posts = rig.mac.requests.filter { $0.path == FakeMac.turnPath }
        #expect(posts.count == 2)
        for (post, text) in zip(posts, ["What time is it?", "And now?"]) {
            let expected = #"{"client_surface":"macos","spoken":true,"text":"\#(text)","thread_id":"\#(FakeMac.thread)"}"#
            let fields = try JSONSerialization.jsonObject(with: post.body)
            #expect(String(decoding: try JSONSerialization.data(withJSONObject: fields, options: .sortedKeys), as: UTF8.self) == expected)
            #expect(post.body.count == expected.utf8.count)
        }
    }

    /// The assistant keeps the context, also after a lock.
    @Test func theNextConversationContinuesTheChat() async throws {
        let rig = try await Rig.ready()
        #expect(await rig.turn("one").problem == nil)
        await rig.gateway.leave()
        await rig.gateway.unlock()
        #expect(await rig.turn("two", in: GatewayConversation(rig.gateway, guardedBy: .server)).problem == nil)
        #expect(rig.mac.count("/api/assistants/izzie/threads") == 1 && rig.mac.count(FakeMac.turnPath) == 2)
    }

    /// The header with the session is only for paired devices; see RequestSigning.swift.
    @Test func eachRequestIsSignedForItsSession() async throws {
        let rig = try await Rig.ready()
        _ = await rig.turn()
        let bytes = try #require(Data(base64Encoded: rig.keychain.mac?.publicKey ?? ""))
        let key = try P256.Signing.PublicKey(x963Representation: bytes)
        let signed = rig.mac.requests.filter { $0.path.hasPrefix("/api/") }
        #expect(signed.count == 4)
        for request in signed {
            #expect(request.headers["X-TA-Session"] == FakeMac.handle)
            let nonce = try #require(request.headers["X-TA-Nonce"])
            let proof = try #require(Data(base64Encoded: request.headers["X-TA-Signature"] ?? ""))
            let digest = SHA256.hash(data: request.body).map { String(format: "%02x", $0) }.joined()
            let text = "ta-request-v1\n\(FakeMac.handle)\n\(nonce)\n\(request.method)\n\(request.path)\n\(digest)"
            #expect(key.isValidSignature(try .init(derRepresentation: proof), for: Data(text.utf8)))
        }
    }

    @Test func theAnswerGrows() async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.streamPath] = .stream(chunk("It is") + chunk("") + chunk(" noon.") + "event: done\ndata: {}\n\n")
        let turn = await rig.turn()
        #expect(turn.grown == ["It is", "It is noon."])
        #expect(turn.problem == nil)
    }

    @Test(arguments: [FakeMac.Reply.fail(.networkConnectionLost), .fail(.timedOut), .json(503, "{}"), .json(409, "{}"), .json(200, "?")])
    func aFailedPostIsNotConfirmedAndNotRepeated(reply: FakeMac.Reply) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = reply
        let end = await rig.turn()
        let problem = try #require(end.problem)
        #expect(problem.turn == .notConfirmed)
        #expect(problem.message.hasPrefix("Not confirmed"))
        await rig.gateway.waitUntilIdle()
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
    }

    @Test func aLostAnswerKeepsItsTextAndIsNotAskedForAgain() async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.streamPath] = .stream(chunk("It is"))
        let turn = await rig.turn()
        #expect(turn.grown == ["It is"])
        #expect(turn.problem?.turn == .sent)
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(rig.mac.count(FakeMac.streamPath) == 1)
    }

    @Test(arguments: ["/api/assistants", FakeMac.turnPath])
    func aSessionThatIsOverSendsNothingAndLocks(path: String) async throws {
        let rig = try await Rig.ready()
        rig.mac[path] = .json(401, "{}")
        let end = await rig.turn()
        let problem = try #require(end.problem)
        #expect(problem.turn == .notSent)
        #expect(problem.endsListening)
        #expect(rig.gateway.state == .locked)
        #expect(rig.gateway.problem == LinkProblem(LinkError.expired))
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
    }

    /// The assistant still writes. The next turn waits until the gateway has answered the cancel.
    @Test func aCancelReachesTheGatewayBeforeTheNextTurn() async throws {
        let rig = try await Rig.ready()
        let answer = rig.mac[FakeMac.streamPath]
        rig.mac[FakeMac.streamPath] = .pieces("text/event-stream", [Data(chunk("It is").utf8)], ends: false)
        rig.mac[FakeMac.cancelPath] = .late(200, #"{"turn_id":"TURN","state":"interrupted"}"#)
        #expect(GatewayConversation(rig.gateway, guardedBy: .server).cancelsRunningTurn)
        let one = Task { await rig.turn("one") }
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        one.cancel()
        try await until { rig.mac.count(FakeMac.cancelPath) == 1 }
        rig.mac[FakeMac.streamPath] = answer
        let two = Task { await rig.turn("two") }
        try await Task.sleep(for: .milliseconds(200))
        #expect(rig.mac.count(FakeMac.turnPath) == 1, "the cancel is not answered yet")
        #expect(await two.value.grown == ["It is noon."])
        #expect(rig.mac.turns(FakeMac.cancelPath) == [FakeMac.turn(1)])
        #expect(rig.mac.count(FakeMac.turnPath) == 2)
        #expect(rig.gateway.problem == nil)
    }

    /// They never left, so they belong to the next turn.
    @Test func wordsCancelledBeforeThePostAreGivenBackOnce() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .late(200, list(mark))
        let one = Task { await rig.turn("one") }
        try await until { rig.mac.count("/api/assistants") == 1 }
        one.cancel()
        _ = await one.value
        await rig.gateway.waitUntilIdle()
        #expect(rig.mac.count(FakeMac.turnPath) == 0)
        #expect(rig.gateway.takeUnsent() == "one")
        #expect(rig.gateway.takeUnsent() == nil, "once only")
    }

    /// The gateway refuses the post while the user speaks over it, so the assistant does not have the words.
    @Test(arguments: [401, 404, 429]) func wordsOfARefusedPostAreGivenBack(status: Int) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = .late(status, "{}")
        let one = Task { await rig.turn("one") }
        try await until { rig.mac.count(FakeMac.turnPath) == 1 }
        one.cancel()
        _ = await one.value
        await rig.gateway.waitUntilIdle()
        #expect(rig.mac.count(FakeMac.turnPath) == 1 && rig.mac.count(FakeMac.cancelPath) == 0)
        #expect(rig.gateway.takeUnsent() == "one")
    }

    /// Nobody knows whether it arrived, so it is not sent again.
    @Test func wordsOfAnUncertainPostAreNotGivenBack() async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = .late(503, "{}")
        let one = Task { await rig.turn("one") }
        try await until { rig.mac.count(FakeMac.turnPath) == 1 }
        one.cancel()
        _ = await one.value
        await rig.gateway.waitUntilIdle()
        #expect(rig.gateway.takeUnsent() == nil)
    }

    @Test func aCancelWithoutAnAnswerIsShown() async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.streamPath] = .silence
        rig.mac[FakeMac.cancelPath] = .json(500, "{}")
        let one = Task { await rig.turn() }
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        one.cancel()
        _ = await one.value
        await rig.gateway.waitUntilIdle()
        #expect(rig.gateway.problem == LinkProblem(LinkError.stopNotConfirmed))
    }

    @Test func leavingCancelsAndLocks() async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.streamPath] = .silence
        let one = Task { await rig.turn() }
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        await rig.gateway.leave()
        _ = await one.value
        #expect(rig.gateway.state == .locked)
        #expect(rig.mac.turns(FakeMac.cancelPath) == [FakeMac.turn(1)])
    }

    @Test func aSpokenYesIsNotSent() async throws {
        let rig = try await Rig.ready()
        let end = await rig.turn("Yes.")
        let problem = try #require(end.problem)
        #expect(problem.turn == .notSent)
        #expect(!problem.endsListening)
        #expect(rig.mac.count("/api/assistants") == 0)
    }

    @Test func eachProblemSaysWhatBecameOfTheTurn() {
        let cases: [(LinkError, LinkProblem.Turn, Bool)] = [
            (.locked, .notSent, true), (.unpaired, .notSent, true), (.notSent("x"), .notSent, true), (.approval, .notSent, false),
            (.notConfirmed, .notConfirmed, true), (.noAnswer, .sent, true), (.failed("x"), .sent, false), (.stopped, .sent, false),
            (.spokenRefused, .sent, true), (.spokenUnmarked(cancelled: true), .sent, true), (.spokenUnmarked(cancelled: false), .sent, true)]
        for (error, turn, ends) in cases {
            let problem = LinkProblem(error)
            #expect(problem.turn == turn, "\(error)")
            #expect(problem.endsListening == ends, "\(error)")
        }
    }
}

/// The server's `is_yes` (crates/trusty-assistants/src/ask/owner_turns.rs), written after it line by line.
private func serverTakesAsYes(_ text: String, id: String) -> Bool {
    func trimmed(_ text: Substring.UnicodeScalarView, start: Bool) -> Substring.UnicodeScalarView {
        var text = text
        while let last = text.last, last.properties.isWhitespace { text.removeLast() }
        while start, let first = text.first, first.properties.isWhitespace { text.removeFirst() }
        return text
    }
    var words = trimmed(text.unicodeScalars[...], start: true)
    if let last = words.last, last == "." || last == "!" { words.removeLast() }
    words = trimmed(words, start: false)
    let lower = String(words).lowercased().unicodeScalars
    guard lower.starts(with: "yes".unicodeScalars) else { return false }
    let rest = lower.dropFirst(3)
    guard let first = rest.first else { return true }
    return first.properties.isWhitespace && trimmed(rest, start: true).elementsEqual(id.lowercased().unicodeScalars)
}

/// An id as the server makes it.
private let actionID = "wa-0123456789"
/// Every scalar that Unicode counts as white space, as Rust and Swift do.
private let spaces = (UInt32(0)...0x3000).compactMap { Unicode.Scalar($0) }.filter { $0.properties.isWhitespace }.map { String($0) }
/// The first five are the ones in the server's own test.
private let serverForms = ["yes", " Yes. ", "YES!", "yes wa-0123456789", "Yes  WA-0123456789.", "yEs .", "\n yes\t!\n",
                           "yes\u{A0}wa-0123456789 !", "\u{3000}YES\u{2009}\u{2009}Wa-0123456789"]
/// The server's `reply_key` (crates/trusty-assistants/src/handoff/decline.rs), written after it line by line.
private func serverDeclines(_ text: String) -> String? {
    var words = text.trimmingCharacters(in: .whitespacesAndNewlines)
    if words.hasSuffix(".") || words.hasSuffix("!") { words.removeLast() }
    let parts = words.split(whereSeparator: \.isWhitespace).map(String.init)
    guard parts.count == 2, ["decline", "cancel", "no"].contains(parts[0].lowercased()) else { return nil }
    return parts[1]
}

/// The two kinds that the server makes, the ones of its tests, and some that an assistant could choose.
private let keys = ["pa-3f9c0a12be", "pa-0123456789", "7b1c2a60-9f4e-4d0a-8c55-0e6f1d2a3b4c", "k-1", "k-pending", "fix-login", "PR_42", "17", "task:login"]
private let ordinaryNos = ["no", "No.", "no thanks", "No thanks!", "no, thanks", "No, thank you.", "cancel that", "Cancel it.", "cancel", "decline",
                           "no problem", "no that's", "no that’s", "no thanks…", "no way?", "no no", "Decline politely.", "cancel the fix-login task", "no \u{FC}berhaupt"]

/// Neither the server nor the app takes them as an approval.
private let otherAnswers = ["yes, do it", "yes, send it", "yep", "ok", "okay.", "yeah", "y", "ok yes", "sure", "ja", "s\u{ED}", "da",
                            "\u{434}\u{430}", "\u{306F}\u{3044}", "\u{FF59}\u{FF45}\u{FF53}", "\"yes\"", "yes?", "yes\u{3002}", "yes but change the subject", "yesterday"]

/// The list of the assistants, with `fields` as the last ones of the default assistant.
private func list(_ fields: String, others: String = "") -> String {
    #"{"default":"izzie","assistants":[{"id":"izzie","name":"Izzie"\#(fields)}\#(others)]}"#
}

private let mark = #","features":["spoken_turn_v1"]"#

private let listsWithoutTheMark = [
    list(""), list(#","features":[]"#), list(#","features":["spoken_turn_v2","spoken_turn","Spoken_Turn_V1"]"#),
    list("", others: #",{"id":"other"\#(mark)}"#), list(#","features":[]"#, others: #",{"id":"other"\#(mark)}"#)
]

private let unclearLists = [
    list(#","features":null"#), list(#","features":"spoken_turn_v1""#), list(#","features":{"spoken_turn_v1":true}"#),
    list(#","features":true"#), list(#","features":["spoken_turn_v1",1]"#), list(#","features":[["spoken_turn_v1"]]"#),
    list(mark, others: #",{"id":"izzie","features":[]}"#), list("", others: #",{"id":"izzie"}"#),
    #"{"default":"izzie","assistants":[],"features":["spoken_turn_v1"]}"#, #"{"default":"izzie","assistants":[{"id":"other"}]}"#,
    #"{"assistants":[{"id":"izzie"\#(mark)}]}"#, #"{"default":"izzie"}"#, "", "<html>"
]

private let failedLists: [(FakeMac.Reply, SpokenTurnRefusal)] = [
    (FakeMac.Reply.fail(.notConnectedToInternet), SpokenTurnRefusal.unreachable), (.fail(.timedOut), .unreachable),
    (.json(404, "{}"), .unusableAnswer), (.json(500, list(mark)), .unusableAnswer), (.json(502, "{}"), .unusableAnswer),
    (.json(401, "{}"), .sessionEnded)
]

private let oldText = "console POST /ask: HTTP 502: x; protocol_mismatch"
private let oldCode = #","code":"spoken_marker_unsupported""#

/// A stream in which the turn fails, with `code` as the last fields of the event.
private func failure(_ text: String, _ code: String) -> FakeMac.Reply {
    .stream("event: failure\ndata: {\"error\":\"\(text)\"\(code)}\n\nevent: done\ndata: {}\n\n")
}

/// #14811: the mark of a spoken turn, from the question before the start to the receipt.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct SpokenTurnTests {
    /// The body of the last turn, and whether it is marked. Its length tells of any other field.
    private func marked(_ rig: Rig, _ text: String) throws -> Bool {
        let body = try #require(rig.mac.requests.last { $0.path == FakeMac.turnPath }).body
        let start = #"{"client_surface":"macos","#, end = #""text":"\#(text)","thread_id":"\#(FakeMac.thread)"}"#
        let fields = try JSONSerialization.jsonObject(with: body)
        let sorted = String(decoding: try JSONSerialization.data(withJSONObject: fields, options: .sortedKeys), as: UTF8.self)
        #expect(body.count == sorted.utf8.count)
        let isMarked = sorted == start + #""spoken":true,"# + end
        #expect(isMarked || sorted == start + end, "\(sorted)")
        return isMarked
    }

    @Test func aClearYesGivesTheGuardOfTheServer() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, list(#","features":["other","spoken_turn_v1"]"#, others: #",{"id":"other","features":7}"#))
        let conversation = try #require(await rig.open().conversation)
        #expect(conversation.approvalGuard == .server)
        #expect(rig.mac.count("/api/assistants") == 1)
        #expect(rig.mac.count("/api/assistants/izzie/threads") == 0, "the question starts nothing")
        #expect(await rig.turn("one", in: conversation).grown == ["It is noon."])
        #expect(try marked(rig, "one"))
    }

    /// The turn goes out as the iPhone app sends it, and its receipt needs no echo.
    @Test(arguments: listsWithoutTheMark)
    func withoutTheMarkOnlyTheAppChecks(body: String) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, body)
        rig.mac[FakeMac.turnPath] = receipt("")
        let conversation = try #require(await rig.open().conversation)
        #expect(conversation.approvalGuard == .appOnly)
        let turn = await rig.turn("one", in: conversation)
        #expect(turn.grown == ["It is noon."] && turn.problem == nil)
        #expect(try !marked(rig, "one"))
        #expect(rig.mac.count(FakeMac.cancelPath) == 0)
    }

    @Test(arguments: unclearLists)
    func anUnclearListStartsNothing(body: String) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, body)
        let start = await rig.open()
        #expect(start.conversation == nil)
        #expect(start.refusal == .unusableAnswer)
    }

    /// Neither a missing echo, nor a new sign-in, nor another answer of the Mac changes it. A new conversation is asked anew.
    @Test func aConversationKeepsItsGuard() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, list(mark))
        let strict = try #require(await rig.open().conversation)
        rig.mac["/api/assistants"] = .json(200, list(""))
        rig.mac[FakeMac.turnPath] = receipt("")
        for text in ["one", "two"] {
            #expect(await rig.turn(text, in: strict).problem == LinkProblem(LinkError.spokenUnmarked(cancelled: true)))
            #expect(try marked(rig, text))
        }
        rig.gateway.lock()
        await rig.gateway.unlock()
        #expect(await rig.turn("three", in: strict).problem == LinkProblem(LinkError.spokenUnmarked(cancelled: true)))
        #expect(try marked(rig, "three"))
        #expect(rig.mac.count(FakeMac.streamPath) == 0)

        let weaker = try #require(await rig.open().conversation)
        #expect(weaker.approvalGuard == .appOnly)
        rig.mac["/api/assistants"] = .json(200, list(mark))
        #expect(await rig.turn("four", in: weaker).problem == nil)
        #expect(try !marked(rig, "four"))
        #expect(await rig.open().conversation?.approvalGuard == .server)
    }

    /// #14811: the app sends nothing that the server takes as an approval: `is_yes` over the case, the spaces and the ends.
    @Test func theAppHoldsEveryYesOfTheServer() {
        for text in serverForms { #expect(serverTakesAsYes(text, id: actionID), "\(text)") }
        for text in otherAnswers + ["yes please", "yes!!", "yes wa-9999999999"] { #expect(!serverTakesAsYes(text, id: actionID), "\(text)") }
        #expect(spaces.count == 25)
        var taken = 0
        for word in ["yes", "Yes", "yEs", "yeS", "YEs", "YeS", "yES", "YES", "yes,", "yep", "ye\u{17F}", "yes\u{301}", "\u{200B}yes", "\u{FEFF}yes"] {
            for space in spaces {
                for rest in ["", space, space + actionID, space + space + actionID.uppercased()] {
                    for end in ["", ".", "!", space + ".", "." + space, "!!", "?", ","] {
                        let text = space + word + rest + end
                        guard serverTakesAsYes(text, id: actionID) else { continue }
                        taken += 1
                        if !SpokenApproval.matches(text) { Issue.record("the app would send \(text.debugDescription)") }
                    }
                }
            }
        }
        #expect(taken == 8 * 25 * 4 * 5)
    }

    @Test(arguments: [list(mark), list("")])
    func aYesAndADeclineAreHeldWithBothGuards(body: String) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, body)
        let conversation = try #require(await rig.open().conversation)
        let declines: [String] = keys.flatMap { ["no \($0)", "Cancel \($0).", " DECLINE  \($0) !"] }
        for text in serverForms + ["yes please", "yes!!"] + declines {
            let turn = await rig.turn(text, in: conversation)
            #expect(turn.grown.isEmpty && turn.problem == LinkProblem(LinkError.approval), "\(text)")
        }
        #expect(rig.mac.count("/api/assistants") == 1, "nothing was sent for them, not even a question")
        #expect(rig.mac.count(FakeMac.turnPath) == 0)
        for text in otherAnswers { #expect(await rig.turn(text, in: conversation).problem == nil, "\(text)") }
        #expect(rig.mac.count(FakeMac.turnPath) == otherAnswers.count)
    }

    @Test func theAppHoldsEveryDeclineOfTheServer() {
        for verb in ["decline", "Decline", "CANCEL", "cancel", "no", "No"] {
            for key in keys {
                for (start, space, end) in [("", " ", ""), (" ", "  ", "."), ("\n", "\t", "!"), ("", "\u{A0}", " ."), ("", " ", "! ")] {
                    let text = start + verb + space + key + end
                    #expect(serverDeclines(text) == key, "\(text)")
                    #expect(SpokenDecline.matches(text), "\(text)")
                }
            }
        }
    }

    @Test(arguments: [list(mark), list("")])
    func anOrdinaryNoIsSent(body: String) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, body)
        let conversation = try #require(await rig.open().conversation)
        for text in ordinaryNos {
            if let key = serverDeclines(text) { #expect(!keys.contains(key), "\(text)") }
            #expect(await rig.turn(text, in: conversation).problem == nil, "\(text)")
        }
        #expect(rig.mac.count(FakeMac.turnPath) == ordinaryNos.count)
    }

    @Test(arguments: failedLists)
    func aFailedCheckIsNamed(reply: FakeMac.Reply, expected: SpokenTurnRefusal) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = reply
        #expect(await rig.open().refusal == expected)
        #expect(rig.mac.count("/api/assistants") == 1)
        #expect(rig.gateway.state == (expected == .sessionEnded ? .locked : .ready))
    }

    @Test func withoutASessionNothingIsAsked() async throws {
        let new = Rig()
        #expect(await new.open().refusal == .notPaired)
        let rig = try await Rig.ready()
        rig.gateway.lock()
        #expect(await rig.open().refusal == .notConnected)
        #expect(rig.mac.count("/api/assistants") == 0)
    }

    /// The chat stays with its assistant when the user chooses another default one.
    @Test func theAssistantOfTheChatCounts() async throws {
        let rig = try await Rig.ready()
        #expect(await rig.turn().problem == nil)
        rig.mac["/api/assistants"] = .json(200, #"{"default":"other","assistants":[{"id":"izzie"},{"id":"other"\#(mark)}]}"#)
        #expect(await rig.open().conversation?.approvalGuard == .appOnly)
        rig.mac["/api/assistants"] = .json(200, #"{"default":"other","assistants":[{"id":"izzie"\#(mark)},{"id":"other"}]}"#)
        #expect(await rig.open().conversation?.approvalGuard == .server)
    }

    @Test(arguments: ["", #","spoken":null"#, #","spoken":false"#, #","spoken":"true""#, #","spoken":1"#, #","spoken":[true]"#])
    func aReceiptWithoutTheMarkIsCancelledAndNotAnswered(end: String) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = receipt(end)
        let turn = await rig.turn()
        #expect(turn.grown.isEmpty)
        #expect(turn.problem == LinkProblem(LinkError.spokenUnmarked(cancelled: true)))
        #expect(rig.mac.turns(FakeMac.cancelPath) == [FakeMac.turn(1)])
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
    }

    @Test(arguments: [FakeMac.Reply.json(500, "{}"), .fail(.networkConnectionLost), .json(200, #"{"turn_id":"TURN","state":"cancelling"}"#),
                      .json(200, #"{"turn_id":"TURN","state":"done"}"#), .json(200, #"{"turn_id":"turn_x","state":"interrupted"}"#)])
    func aCancelThatFailsAsWellIsSaid(reply: FakeMac.Reply) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = receipt("")
        rig.mac[FakeMac.cancelPath] = reply
        let turn = await rig.turn()
        #expect(turn.grown.isEmpty)
        #expect(turn.problem == LinkProblem(LinkError.spokenUnmarked(cancelled: false)))
        #expect(turn.problem?.message.contains("did not confirm the cancel") == true)
        #expect(rig.mac.count(FakeMac.cancelPath) == 1)
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
    }

    /// The mark is confirmed, but the turn may be in another chat.
    @Test(arguments: ["", #","thread":null"#, #","thread":"x""#, #","thread":{}"#, #","thread":{"id":"thr_fedcba9876543210"}"#])
    func aReceiptWithoutThisChatIsCancelledToo(thread: String) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = .json(200, #"{"turn_id":"TURN","spoken":true\#(thread)}"#)
        let turn = await rig.turn()
        #expect(turn.grown.isEmpty)
        #expect(turn.problem == LinkProblem(LinkError.spokenUnmarked(cancelled: true)))
        #expect(rig.mac.turns(FakeMac.cancelPath) == [FakeMac.turn(1)])
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
    }

    /// The gateway also sends it when the chat server took the turn and its answer was lost.
    @Test func a502OnThePostIsNotConfirmedAndNotRepeated() async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = .json(502, "{}")
        #expect(await rig.turn().problem == LinkProblem(LinkError.notConfirmed))
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
    }

    /// The post only stores the turn. An older assistant refuses when the stream asks it.
    @Test(arguments: [(oldText, oldCode), ("x", oldCode), (oldText, ""), (oldText, #","code":7"#)])
    func anOlderAssistantRefusesInTheStream(text: String, code: String) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.streamPath] = failure(text, code)
        let turn = await rig.turn()
        #expect(turn.grown.isEmpty)
        #expect(turn.problem == LinkProblem(LinkError.spokenRefused))
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(rig.mac.count(FakeMac.streamPath) == 1)
    }

    @Test(arguments: [("console POST /ask: HTTP 502: x; ask", ""), ("console POST /ask: HTTP 500: x; protocol_mismatch", ""),
                      ("x", #","code":"other""#), ("x", #","code":null"#)])
    func anyOtherFailureStaysOne(text: String, code: String) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.streamPath] = failure(text, code)
        #expect(await rig.turn().problem == LinkProblem(LinkError.failed(text)))
    }

    /// The question was answered for izzie, but the first turn goes to the new default assistant, an older one.
    @Test func anotherDefaultAssistantAfterTheCheckIsStoppedByItsRefusal() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, list(mark))
        let conversation = try #require(await rig.open().conversation)
        let other = "/api/assistants/other", turn = FakeMac.turn(9)
        rig.mac["/api/assistants"] = .json(200, #"{"default":"other","assistants":[{"id":"izzie"\#(mark)},{"id":"other","features":[]}]}"#)
        rig.mac[other + "/threads"] = .json(200, #"{"id":"\#(FakeMac.thread)","assistant":"other"}"#)
        rig.mac[other + "/chat/turn"] = .json(200, #"{"turn_id":"\#(turn)","thread":{"id":"\#(FakeMac.thread)"},"spoken":true}"#)
        rig.mac[other + "/chat/stream/*"] = failure(oldText, oldCode)
        let end = await rig.turn(in: conversation)
        #expect(end.grown.isEmpty)
        #expect(end.problem == LinkProblem(LinkError.spokenRefused))
        #expect(end.problem?.endsListening == true)
        #expect(rig.mac.count(other + "/chat/turn") == 1)
        #expect(rig.mac.count(FakeMac.turnPath) == 0)
        #expect(await rig.open().conversation?.approvalGuard == .appOnly, "the next conversation asks for the new one")
    }

    @Test func eachSpokenRefusalHasOneSentence() {
        let texts = SpokenTurnRefusal.allCases.map(\.localizedDescription)
        #expect(Set(texts).count == SpokenTurnRefusal.allCases.count)
        for text in texts { #expect(text.hasSuffix(".") && text.filter { $0 == "." }.count == 1, "\(text)") }
    }

    /// The page writes "Not sent." before the text.
    @Test func noTextRepeatsNotSent() {
        for error in [LinkError.locked, .unpaired, .expired, .connecting, .approval, .cancelledBeforeSending, .notSent("x")] {
            let problem = LinkProblem(error)
            #expect(problem.turn == .notSent && !problem.message.hasPrefix("Not sent"), "\(error)")
        }
        #expect(LinkProblem(LinkError.notSent("x")).message == "x")
        #expect(LinkProblem(LinkError.approval).message.hasPrefix("Trusty Voice does not approve or decline actions. Do that in Trusty Assistants."))
    }
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct MarinVoiceTests {
    private static let kind = "application/x-ndjson"
    /// Two samples: 0.5 and -1.
    private static let sound = Data("{\"audio\":\"\(Data([0x00, 0x40, 0x00, 0x80]).base64EncodedString())\"}\n".utf8)
    private static let done = Data("{\"done\":true}\n".utf8)

    @Test func theSoundComesFromTheGatewayAsSamples() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/speech"] = .pieces(Self.kind, [Self.sound, Self.done], ends: true)
        let sound = await rig.sound()
        #expect(sound.samples == [0.5, -1])
        #expect(sound.error == nil)
        #expect(rig.gateway.voice(in: rig.ticket).sampleRate == 24_000)
        let request = try #require(rig.mac.requests.last)
        #expect(try JSONDecoder().decode([String: String].self, from: request.body) == ["text": "It is noon.", "conversation": rig.ticket.id])
        #expect(request.headers["X-TA-Session"] == FakeMac.handle)
    }

    @Test(arguments: [(429, MarinProblem.busy), (503, .refused), (413, .tooLong)])
    func withoutMarinThereIsAReasonAndNoOtherSound(status: Int, problem: MarinProblem) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/speech"] = .json(status, "{}")
        let sound = await rig.sound()
        #expect(sound.samples.isEmpty)
        let error = sound.error as? LinkProblem
        #expect(error == LinkProblem(problem))
        #expect(rig.mac.count("/api/speech") == 1)
        #expect(rig.gateway.state == .ready, "the written answer goes on")
    }

    /// #14837: only an answer with this code is the limit. The amounts are those of the gateway.
    @Test func theDailyLimitIsNamedWithItsAmounts() async throws {
        let rig = try await Rig.ready()
        let body = #"{"error":"x","code":"marin_daily_limit","spent_today_usd":20.5,"limit_usd":20,"resets_at":"2026-12-31T00:00:00-05:00"}"#
        rig.mac["/api/speech"] = .json(429, body)
        let limit = await rig.sound().error as? LinkProblem
        #expect(limit?.message == MarinRefusal(status: 429, body: Data(body.utf8)).message())
        #expect(limit?.endsListening == false && limit != LinkProblem(MarinProblem.busy))
        rig.mac["/api/speech"] = .json(503, #"{"error":"x","code":"marin_usage_unavailable"}"#)
        #expect(await rig.sound().error as? LinkProblem == LinkProblem(MarinRefusal.usageUnreadable.message(), turn: .sent, endsListening: false))
        rig.mac["/api/speech"] = .json(429, #"{"code":"other"}"#)
        #expect(await rig.sound().error as? LinkProblem == LinkProblem(MarinProblem.busy))
        #expect(rig.gateway.state == .ready)
    }

    @Test func aTimeOutIsNamedForTheKit() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/speech"] = .fail(.timedOut)
        let error = await rig.sound().error as? SpeechSourceError
        #expect(error == .timedOut)
    }

    @Test func aSessionThatIsOverLocks() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/speech"] = .json(401, "{}")
        let problem = await rig.sound().error as? LinkProblem
        #expect(problem?.endsListening == true)
        #expect(rig.gateway.state == .locked)
    }

    @Test func aCancelledReaderClosesTheRequest() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/speech"] = .pieces(Self.kind, [Self.sound], ends: false)
        let reading = Task { await rig.sound() }
        try await until { rig.mac.count("/api/speech") == 1 }
        reading.cancel()
        _ = await reading.value
        try await until { rig.mac.closed("/api/speech") == 1 }
    }
}
