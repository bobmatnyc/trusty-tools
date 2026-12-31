import CryptoKit
import Foundation
import LocalAuthentication
import os
import Testing
@testable import TrustyVoice

@MainActor struct Rig {
    let mac = FakeMac()
    let keychain = FakeKeychain()
    let prompts = Box(0)
    let link: AssistantLink

    init(clock: SignInClock = .live) { link = Self.link(keychain, prompts, clock: clock) }

    static func link(_ keychain: FakeKeychain, _ prompts: Box<Int>, refusal: LAError.Code? = nil,
                     clock: SignInClock = .live) -> AssistantLink {
        AssistantLink(store: keychain.store, authorize: { _ in
            prompts.value += 1
            if let refusal { throw LAError(refusal) }
        }, configuration: FakeMac.configuration, pollPause: .milliseconds(1), clock: clock)
    }

    static func paired() async throws -> Rig {
        let rig = Rig()
        await rig.pair()
        try #require(rig.link.phase == .ready)
        return rig
    }

    /// The owner reads the code and confirms the address.
    func pair(code: String? = nil) async {
        link.read(code: code ?? mac.code())
        if let offer = link.offer { await link.pair(with: offer) } else { Issue.record("no offer") }
    }

    func failure(_ text: String = "What time is it?") async -> LinkError? {
        do { _ = try await link.ask(text, marked: false) } catch { return error as? LinkError }
        return nil
    }
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct AssistantLinkTests {
    @Test func nothingHappensBeforeATap() {
        let rig = Rig()
        #expect(rig.link.phase == .unpaired)
        #expect(rig.mac.requests.isEmpty)
        #expect(rig.prompts.value == 0)
    }

    @Test(arguments: ["", "hello", "https://example.com", "trustypair://pair?origin=http://a.invalid&token=abcdefghijklmnopqrstuv",
                      "trustypair://pair?origin=https://a.invalid&token=short"])
    func aWrongCodeIsNamed(code: String) async {
        let rig = Rig()
        rig.link.read(code: code)
        #expect(rig.link.offer == nil)
        #expect(rig.link.issue == .notAPairingCode)
        #expect(rig.link.phase == .unpaired)
        #expect(rig.prompts.value == 0)
    }

    @Test func aCodeAloneDoesNothing() async throws {
        let rig = Rig()
        rig.link.read(code: rig.mac.code())
        for _ in 0..<50 { await Task.yield() }
        let offer = try #require(rig.link.offer)
        #expect(offer.address == rig.mac.host)
        #expect(rig.link.phase == .unpaired)
        #expect(rig.prompts.value == 0)
        #expect(rig.keychain.mac == nil)
        #expect(rig.mac.requests.isEmpty)
        rig.link.dropOffer()
        await rig.link.pair(with: offer)
        #expect(rig.prompts.value == 0, "a dropped offer cannot be confirmed")
        rig.link.read(code: rig.mac.code())
        await rig.link.pair(with: try #require(rig.link.offer))
        #expect(rig.link.phase == .ready)
        #expect(rig.link.host == offer.address)
    }

    @Test(arguments: [("https://mac.example", "mac.example"), ("https://mac.example/", "mac.example"),
                      ("https://mac.example:8443", "mac.example:8443"), ("https://\u{430}pple.example", "xn--pple-43d.example"),
                      ("https://mac.example@evil.example.com", nil), ("https://mac.example:443@evil.example.com", nil),
                      ("https://mac.example\\@evil.example.com", nil), ("https://mac.example%40evil.example.com", nil),
                      ("https://mac.example%2eevil.example.com", nil), ("https://mac.example/evil", nil)] as [(String, String?)])
    func theAddressShownIsTheOneContacted(origin: String, address: String?) throws {
        var code = URLComponents()
        code.scheme = "trustypair"
        code.host = "pair"
        code.queryItems = [URLQueryItem(name: "origin", value: origin), URLQueryItem(name: "token", value: String(repeating: "b", count: 64))]
        let text = try #require(code.string)
        #expect((try? PairingOffer(code: text))?.address == address)
    }

    @Test func pairingWaitsForTheMacAndKeepsNoToken() async throws {
        let rig = Rig()
        rig.mac["/mobile/enroll"] = .json(202, #"{"pending":true}"#)
        let pairing = Task { await rig.pair(code: " \(rig.mac.code())\n") }
        try await until { rig.mac.count("/mobile/enroll") > 1 }
        #expect(rig.link.fingerprint == rig.keychain.mac?.fingerprint)
        #expect(rig.keychain.mac?.pendingToken != nil)
        rig.mac["/mobile/enroll"] = .json(200, #"{"identity":"mac"}"#)
        await pairing.value
        #expect(rig.link.phase == .ready)
        #expect(rig.link.fingerprint == nil)
        #expect(rig.keychain.mac?.pendingToken == nil)
        #expect(rig.keychain.mac?.identity == "mac")
        await rig.pair()
        #expect(rig.link.issue == .alreadyPaired)
    }

    @Test func theProofsAreSignedAsTheGatewayChecksThem() async throws {
        let rig = try await Rig.paired()
        _ = try await rig.link.ask("What time is it?", marked: false)
        let publicKey = try #require(rig.keychain.mac?.publicKey)
        let keyBytes = try #require(Data(base64Encoded: publicKey))
        let key = try P256.Signing.PublicKey(x963Representation: keyBytes)
        func isValid(_ signature: String?, _ text: String) throws -> Bool {
            let bytes = try #require(Data(base64Encoded: signature ?? ""))
            return key.isValidSignature(try .init(derRepresentation: bytes), for: Data(text.utf8))
        }
        let opening = try #require(rig.mac.requests.first { $0.path == "/mobile/session" })
        let fields = try JSONDecoder().decode([String: String].self, from: opening.body)
        #expect(try isValid(fields["proof"], "ta-mobile-session-v1\n\(FakeMac.handle)\n\(publicKey)"))
        let signed = rig.mac.requests.filter { $0.path.hasPrefix("/api/") }
        #expect(signed.count == 4)
        for request in signed {
            let nonce = try #require(request.headers["X-TA-Nonce"])
            let digest = SHA256.hash(data: request.body).map { String(format: "%02x", $0) }.joined()
            #expect(request.headers["X-TA-Session"] == FakeMac.handle)
            #expect(try isValid(request.headers["X-TA-Signature"],
                                "ta-request-v1\n\(FakeMac.handle)\n\(nonce)\n\(request.method)\n\(request.path)\n\(digest)"))
        }
        #expect(Set(signed.compactMap { $0.headers["X-TA-Nonce"] }).count == 4)
    }

    @Test func aRefusedCodeIsForgotten() async {
        let rig = Rig()
        rig.mac["/mobile/enroll"] = .json(403, "{}")
        await rig.pair()
        #expect(rig.link.issue == .codeRefused)
        #expect(rig.link.phase == .unpaired)
        #expect(rig.keychain.mac == nil)
    }

    @Test func aCancelledFaceIDStoresNothing() async throws {
        let rig = Rig()
        let link = Rig.link(rig.keychain, rig.prompts, refusal: .userCancel)
        link.read(code: rig.mac.code())
        await link.pair(with: try #require(link.offer))
        #expect(link.issue == .unlockCancelled)
        #expect(link.phase == .unpaired)
        #expect(rig.keychain.mac == nil)
        #expect(rig.mac.requests.isEmpty)
    }

    @Test func eachUnlockAsksTheOwner() async throws {
        let rig = try await Rig.paired()
        rig.link.lock()
        #expect(rig.link.phase == .locked)
        #expect(await rig.failure() == .locked)
        #expect(rig.mac.count("/api/assistants") == 0)
        await rig.link.unlock()
        #expect(rig.link.phase == .ready)
        #expect(rig.prompts.value == 2)
        let restarted = Rig.link(rig.keychain, rig.prompts)
        #expect(restarted.phase == .locked, "a new start of the app is locked")
    }

    @Test func anUnlockTellsUnreachableRevokedAndNotReadyApart() async throws {
        let rig = try await Rig.paired()
        let cases: [(FakeMac.Reply, LinkError, AssistantLink.Phase)] = [
            (.fail(.cannotConnectToHost), .unreachable, .locked), (.json(503, "{}"), .service(503), .locked),
            (.json(403, "{}"), .revoked, .revoked)]
        for (reply, issue, phase) in cases {
            rig.link.lock()
            rig.mac["/mobile/challenge"] = reply
            await rig.link.unlock()
            #expect(rig.link.issue == issue)
            #expect(rig.link.phase == phase)
            #expect(rig.keychain.mac != nil)
        }
    }

    @Test func anotherMacIsRefused() async throws {
        let rig = try await Rig.paired()
        rig.link.lock()
        rig.mac["/mobile/session"] = .json(200, #"{"session":"\#(FakeMac.handle)","identity":"other"}"#)
        await rig.link.unlock()
        #expect(rig.link.issue == .wrongMac)
        #expect(rig.link.phase == .locked)
    }

    @Test func unpairingRemovesWhatIsStoredOrSaysSo() async throws {
        let rig = try await Rig.paired()
        rig.keychain.fail(true)
        rig.link.unpair()
        #expect(rig.link.issue == .storage)
        #expect(rig.link.phase == .locked)
        rig.keychain.fail(false)
        rig.link.unpair()
        #expect(rig.keychain.mac == nil)
        #expect(rig.link.phase == .unpaired)
        #expect(rig.link.host == nil)
        #expect(await rig.failure() == .unpaired, "an unlock would not help")
    }

    /// The pairing of this app is under a name of its own.
    @Test func theKeychainNameBelongsToThisApp() {
        #expect(LocalIdentifiers.service("mobile-pairing") == Bundle.main.bundleIdentifier.map { $0 + ".mobile-pairing" })
        #expect(Bundle.main.object(forInfoDictionaryKey: "CFBundleURLTypes") == nil)
    }
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct AssistantTurnTests {
    @Test func aTurnIsPostedOnceAsTextIntoOneNewChat() async throws {
        let rig = try await Rig.paired()
        #expect(try await rig.link.ask("What time is it?", marked: false) == "It is noon.")
        #expect(try await rig.link.ask("And now?", marked: false) == "It is noon.")
        #expect(rig.mac.count("/api/assistants/izzie/threads") == 1)
        let posts = rig.mac.requests.filter { $0.path == FakeMac.turnPath }
        #expect(posts.count == 2)
        #expect(try JSONDecoder().decode([String: String].self, from: posts[0].body)
            == ["text": "What time is it?", "thread_id": FakeMac.thread, "client_surface": "ios"])
        // The order of the keys is not fixed, so the length stands for the rest of the bytes.
        #expect(posts[0].body.count == #"{"text":"What time is it?","thread_id":"\#(FakeMac.thread)","client_surface":"ios"}"#.utf8.count)
        let paths = rig.mac.requests.map(\.route)
        let post = try #require(paths.firstIndex(of: FakeMac.turnPath))
        #expect(paths[post + 1] == FakeMac.streamPath, "the stream runs the turn, so it follows the post at once")
    }

    /// The Mac may have taken the turn in all these cases.
    @Test(arguments: [FakeMac.Reply.fail(.networkConnectionLost), .fail(.timedOut), .json(502, "{}"), .json(409, "{}"), .json(200, "?")])
    func anUncertainPostIsReportedAndNotRepeated(reply: FakeMac.Reply) async throws {
        let rig = try await Rig.paired()
        rig.mac[FakeMac.turnPath] = reply
        #expect(await rig.failure() == .notConfirmed)
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
        #expect(!rig.link.isAsking)
    }

    @Test(arguments: [FakeMac.Reply.fail(.networkConnectionLost), .stream("event: keepalive\ndata: {}\n\n"), .json(410, "{}")])
    func aLostAnswerIsReportedAndNothingIsRepeated(reply: FakeMac.Reply) async throws {
        let rig = try await Rig.paired()
        rig.mac[FakeMac.streamPath] = reply
        #expect(await rig.failure() == .noAnswer)
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(rig.mac.count(FakeMac.streamPath) == 1)
    }

    @Test func aFailureOfTheAssistantShowsItsReason() async throws {
        let rig = try await Rig.paired()
        rig.mac[FakeMac.streamPath] = .stream("event: failure\ndata: {\"error\": \"no model\"}\n\nevent: done\ndata: {}\n\n")
        #expect(await rig.failure() == .failed("no model"))
    }

    @Test func anUnreachableMacGetsNoTurn() async throws {
        let rig = try await Rig.paired()
        rig.mac["/api/assistants"] = .fail(.notConnectedToInternet)
        let failure = await rig.failure()
        #expect(failure?.localizedDescription.hasPrefix("Not sent. Your Mac cannot be reached.") == true)
        #expect(rig.mac.count(FakeMac.turnPath) == 0)
    }

    @Test(arguments: ["/api/assistants", FakeMac.turnPath])
    func anExpiredSessionSendsNothingAndAsksForAnUnlock(path: String) async throws {
        let rig = try await Rig.paired()
        rig.mac[path] = .json(401, "{}")
        #expect(await rig.failure() == .notSent("The session with your Mac has ended."))
        #expect(rig.link.phase == .locked)
        #expect(rig.link.issue == .expired)
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
        await rig.link.unlock()
        #expect(rig.link.phase == .ready)
    }

    /// The sign-in window ends before the first request of a turn, or just before the post.
    @Test(arguments: [false, true])
    func aSignInOlderThanTwelveHoursSendsNoTurn(atPost: Bool) async throws {
        let time = OSAllocatedUnfairLock(initialState: TimeInterval(0))
        let clock = SignInClock(continuous: { time.withLock { $0 } }, wall: { Date(timeIntervalSince1970: time.withLock { $0 }) })
        let rig = Rig(clock: clock)
        await rig.pair()
        time.withLock { $0 = SignInWindow.cap - 1 }
        #expect(await rig.failure() == nil)
        let turns = rig.mac.count(FakeMac.turnPath)
        if atPost {
            rig.link.beforePost = { time.withLock { $0 = SignInWindow.cap } }
        } else {
            time.withLock { $0 = SignInWindow.cap }
        }
        #expect(await rig.failure() == .notSent(SignInExpiry.cap.message))
        #expect(rig.mac.count(FakeMac.turnPath) == turns)
        #expect(rig.link.phase == .locked)
        #expect(rig.link.issue == .expired)
        rig.link.beforePost = {}
        await rig.link.unlock()
        #expect(rig.link.phase == .ready)
        #expect(await rig.failure() == nil)
    }

    @Test func aSignInThatEndsDuringPairingOpensNoSession() async throws {
        let time = OSAllocatedUnfairLock(initialState: TimeInterval(0))
        let rig = Rig(clock: SignInClock(continuous: { time.withLock { $0 } }, wall: { Date(timeIntervalSince1970: time.withLock { $0 }) }))
        rig.mac["/mobile/enroll"] = .json(202, "{}")
        let pairing = Task { await rig.pair() }
        try await until { rig.mac.count("/mobile/enroll") > 0 }
        time.withLock { $0 = SignInWindow.cap }
        rig.mac["/mobile/enroll"] = .json(200, #"{"identity":"mac"}"#)
        await pairing.value
        #expect(rig.mac.count("/mobile/session") == 0)
        #expect(rig.link.phase == .locked)
        #expect(rig.link.issue == .expired)
        await rig.link.unlock()
        #expect(rig.link.phase == .ready)
    }

    @Test func aClosedSessionSignsNothing() throws {
        let base = try #require(URL(string: "https://mac.invalid/api"))
        let session = NativeSession(key: .simulator(P256.Signing.PrivateKey()), base: base, challenge: FakeMac.handle,
                                    authority: SignInAuthority(), configuration: FakeMac.configuration())
        let request = URLRequest(url: base.appending(path: "assistants"))
        #expect(try session.signed(request).value(forHTTPHeaderField: "X-TA-Signature") != nil)
        session.close()
        #expect(throws: SignInExpiry.locked) { try session.signed(request) }
    }

    @Test func aCancelStopsTheAssistantToo() async throws {
        let rig = try await Rig.paired()
        rig.mac[FakeMac.streamPath] = .silence
        for (state, expected) in [("interrupted", LinkError.stopped), ("done", .stoppedTooLate), ("cancelling", .stopNotConfirmed)] {
            rig.mac[FakeMac.cancelPath] = .json(200, #"{"turn_id":"TURN","state":"\#(state)"}"#)
            let streams = rig.mac.count(FakeMac.streamPath), cancels = rig.mac.count(FakeMac.cancelPath)
            let asking = Task { await rig.failure() }
            try await until { rig.mac.count(FakeMac.streamPath) > streams }
            if state == "done" { rig.link.cancelTurn() } else { asking.cancel() }
            #expect(await asking.value == expected)
            #expect(rig.mac.count(FakeMac.cancelPath) == cancels + 1)
        }
    }

    @Test func aCancelBeforeThePostSendsNothing() async throws {
        let rig = try await Rig.paired()
        rig.mac["/api/assistants"] = .silence
        let asking = Task { await rig.failure() }
        try await until { rig.mac.count("/api/assistants") == 1 }
        asking.cancel()
        #expect(await asking.value == .cancelledBeforeSending)
        #expect(rig.mac.count(FakeMac.turnPath) == 0)
    }

    @Test func aLockDuringTheAnswerDoesNotLookLikeACancel() async throws {
        let rig = try await Rig.paired()
        rig.mac[FakeMac.streamPath] = .silence
        let asking = Task { await rig.failure() }
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        rig.link.lock()
        #expect(await asking.value == .noAnswer)
        #expect(rig.mac.count(FakeMac.cancelPath) == 0)
    }

    @Test func aCancelNamesTheTurnThatRuns() async throws {
        let rig = try await Rig.paired()
        _ = try await rig.link.ask("one", marked: false)
        rig.mac[FakeMac.streamPath] = .silence
        let asking = Task { await rig.failure("two") }
        try await until { rig.mac.count(FakeMac.streamPath) == 2 }
        rig.link.cancelTurn()
        #expect(await asking.value == .stopped)
        #expect(rig.mac.turns(FakeMac.cancelPath) == [FakeMac.turn(2)])
    }

    /// Turn one was given up on, and the Mac is slow to confirm its cancel. Turn two waits for that.
    private func turnTwoWaits(_ rig: Rig) async throws -> (Task<LinkError?, Never>, Task<LinkError?, Never>) {
        rig.mac[FakeMac.streamPath] = .silence
        rig.mac[FakeMac.cancelPath] = .late(200, #"{"turn_id":"TURN","state":"interrupted"}"#)
        let one = Task { await rig.failure("one") }
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        one.cancel()
        let two = Task { await rig.failure("two") }
        try await until { rig.mac.count(FakeMac.cancelPath) == 1 }
        for _ in 0..<50 { await Task.yield() }
        return (one, two)
    }

    @Test func aCancelAlsoEndsTheTurnThatWaits() async throws {
        let rig = try await Rig.paired()
        let (one, two) = try await turnTwoWaits(rig)
        rig.link.cancelTurn()
        #expect(await two.value == .cancelledBeforeSending)
        #expect(await one.value == .stopped)
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(rig.mac.turns(FakeMac.cancelPath) == [FakeMac.turn(1)])
        #expect(!rig.link.isAsking)
    }

    @Test func leavingTheAppAlsoEndsTheTurnThatWaits() async throws {
        let rig = try await Rig.paired()
        let (one, two) = try await turnTwoWaits(rig)
        await rig.link.leaveScreen(holding: FakeBackgroundTime())?.value
        #expect(await two.value == .cancelledBeforeSending)
        #expect(await one.value == .stopped)
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
    }

    @Test func leavingTheAppCancelsAndLocks() async throws {
        let rig = try await Rig.paired()
        let time = FakeBackgroundTime()
        rig.mac[FakeMac.streamPath] = .silence
        let asking = Task { await rig.failure() }
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        let leaving = rig.link.leaveScreen(holding: time)
        #expect(rig.link.phase == .locked, "at once")
        #expect(time.begins == 1)
        #expect(time.ends == 0)
        await leaving?.value
        #expect(await asking.value == .stopped)
        #expect(rig.mac.turns(FakeMac.cancelPath) == [FakeMac.turn(1)])
        #expect(time.ends == 1)
        let idle = FakeBackgroundTime()
        #expect(rig.link.leaveScreen(holding: idle) == nil)
        #expect(idle.begins == 0, "nothing to wait for")
    }

    @Test func theEndOfTheBackgroundTimeEndsTheSession() async throws {
        let rig = try await Rig.paired()
        let time = FakeBackgroundTime()
        rig.mac[FakeMac.streamPath] = .silence
        rig.mac[FakeMac.cancelPath] = .silence
        let asking = Task { await rig.failure() }
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        let leaving = rig.link.leaveScreen(holding: time, grace: .seconds(3600))
        try await until { rig.mac.count(FakeMac.cancelPath) == 1 }
        time.expire()
        #expect(time.ends == 1)
        #expect(await asking.value == .stopNotConfirmed)
        await leaving?.value
        #expect(rig.link.phase == .locked)
    }

    @Test func aQuickReturnKeepsTheNewSession() async throws {
        let rig = try await Rig.paired()
        let answer = rig.mac[FakeMac.streamPath]
        rig.mac[FakeMac.streamPath] = .silence
        rig.mac[FakeMac.cancelPath] = .late(200, #"{"turn_id":"TURN","state":"interrupted"}"#)
        let one = Task { await rig.failure("one") }
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        let leaving = rig.link.leaveScreen(holding: FakeBackgroundTime())
        rig.mac[FakeMac.streamPath] = answer
        await rig.link.unlock()
        #expect(rig.link.phase == .ready)
        #expect(try await rig.link.ask("two", marked: false) == "It is noon.")
        await leaving?.value
        #expect(await one.value == .stopped)
        #expect(rig.link.phase == .ready)
        #expect(try await rig.link.ask("three", marked: false) == "It is noon.")
    }

    /// The receipt of turn one arrives when another pairing is in use.
    @Test func aLateAnswerDoesNotTouchANewPairing() async throws {
        let rig = try await Rig.paired()
        let receipt = #"{"turn_id":"TURN","attachments":[],"thread":{"id":"\#(FakeMac.thread)"}}"#
        rig.mac[FakeMac.turnPath] = .late(200, receipt)
        let one = Task { await rig.failure("one") }
        try await until { rig.mac.count(FakeMac.turnPath) == 1 }
        rig.link.unpair()
        rig.mac[FakeMac.turnPath] = .json(200, receipt)
        await rig.pair()
        #expect(await one.value == .notConfirmed)
        #expect(try await rig.link.ask("two", marked: false) == "It is noon.")
        try await Task.sleep(for: .milliseconds(1_200))
        #expect(rig.link.phase == .ready)
        #expect(rig.link.issue == nil)
        #expect(rig.mac.turns(FakeMac.streamPath) == [FakeMac.turn(2)])
        #expect(rig.mac.count("/api/assistants/izzie/threads") == 2, "a new pairing has a new chat")
    }

    @Test func aLockJustBeforeThePostSaysThatNothingWasSent() async throws {
        let rig = try await Rig.paired()
        rig.link.beforePost = { [link = rig.link] in link.lock() }
        #expect(await rig.failure() == .locked)
        #expect(rig.mac.count(FakeMac.turnPath) == 0)
    }

    @Test func aSpokenYesIsNotSent() async throws {
        let rig = try await Rig.paired()
        #expect(await rig.failure("Yes.") == .approval)
        #expect(rig.mac.count("/api/assistants") == 0)
    }

    @Test(arguments: HeldTurnTests.declines)
    func aSpokenDeclineIsNotSent(text: String) async throws {
        let rig = try await Rig.paired()
        #expect(await rig.failure(text) == .approval)
        #expect(rig.mac.count("/api/assistants") == 0 && rig.mac.count(FakeMac.turnPath) == 0)
    }

    @Test func anOrdinaryNoIsSent() async throws {
        let rig = try await Rig.paired()
        for text in HeldTurnTests.ordinaryNos { #expect(await rig.failure(text) == nil, "\(text)") }
        let sent = try rig.mac.requests.filter { $0.path == FakeMac.turnPath }
            .map { try JSONDecoder().decode([String: String].self, from: $0.body)["text"] }
        #expect(sent == HeldTurnTests.ordinaryNos)
    }
}

/// #14855: the forms that `reply_key` in crates/trusty-assistants/src/handoff/decline.rs takes: one of three words in any
/// case, the key of a proposal, and "." or "!" at the end.
struct HeldTurnTests {
    static let declines = ["decline pa-3f9c0a12be", "Cancel pa-3f9c0a12be.", " NO  PA-3F9C0A12BE !", "no\u{00A0}k-1", "decline k-pending",
                           "No 7b1c2a60-9f4e-4d0a-8c55-0e6f1d2a3b4c!", "cancel \n fix-login"]
    static let ordinaryNos = ["no", "No.", "no thanks", "No thanks!", "no, thanks", "cancel that", "Cancel it.", "cancel", "decline",
                              "no that's", "no no", "No, cancel the fix-login task.", "not pa-3f9c0a12be"]

    @Test(arguments: declines + ["yes", "Yes wa-0123456789."])
    func aYesAndADeclineAreHeld(text: String) { #expect(HeldTurn.matches(text)) }

    @Test(arguments: ordinaryNos + ["", "yes, go on"])
    func otherTextsPass(text: String) { #expect(!HeldTurn.matches(text)) }
}

struct SpokenApprovalTests {
    @Test(arguments: ["yes", "Yes.", " YES! ", "yes wa-0123456789", "Yes\u{00A0}WA-0123456789.", "yes \n pa-1 !", "yes please"])
    func aShortYesIsFound(text: String) { #expect(SpokenApproval.matches(text)) }

    @Test(arguments: ["", "yes, go on", "yes, please", "Yes, please.", "Yeah.", "Okay.", "OK", "Go ahead.", "yes do it now", "no", "yesterday", "What does yes mean?"])
    func otherTextsPass(text: String) { #expect(!SpokenApproval.matches(text)) }
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct AssistantRepliesTests {
    @Test func theRefusalsSayWhereToGoOn() {
        #expect(LinkError.unpaired.localizedDescription.hasPrefix("No Mac is paired, so Conversation does not listen."))
        #expect(LinkError.approval.localizedDescription.hasPrefix("This app does not approve or decline actions. Do that in Trusty Assistants or on your Mac."))
    }

    @Test func theNoticeAndTheAnswersFollowTheLink() async throws {
        let rig = Rig()
        let replies = AssistantReplies(link: rig.link)
        let unpaired = replies.notice
        #expect(unpaired.contains("Mac"))
        await rig.pair()
        try await until { replies.notice.hasPrefix("Connected to your Mac.") }
        try await replies.prepare()
        #expect(try await replies.reply(to: "Hello") == Reply(text: "It is noon."))
        rig.link.lock()
        try await until { replies.notice.hasPrefix("A Mac is paired but not connected.") }
        await #expect(throws: LinkError.locked) { try await replies.reply(to: "Hello") }
        rig.link.unpair()
        try await until { replies.notice == unpaired }
        await #expect(throws: LinkError.unpaired) { try await replies.reply(to: "Hello") }
    }

    @Test func anUnreadablePairingIsNotTakenForNone() async {
        let rig = Rig()
        rig.keychain.fail(true)
        let link = Rig.link(rig.keychain, rig.prompts)
        #expect(link.phase == .locked)
        await #expect(throws: LinkError.locked) { try await AssistantReplies(link: link).reply(to: "Hello") }
    }
}
