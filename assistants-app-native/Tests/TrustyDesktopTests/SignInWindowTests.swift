import CryptoKit
import Foundation
import XCTest
import os
@testable import TrustyDesktop

/// A clock the test moves by hand; `continuous` and `wall` move apart to fake a clock change.
private final class FakeSignInClock: Sendable {
    private let state = OSAllocatedUnfairLock(initialState: (continuous: 1000.0, wall: Date(timeIntervalSince1970: 2_000_000_000)))
    var clock: SignInClock {
        SignInClock(continuous: { self.state.withLock { $0.continuous } }, wall: { self.state.withLock { $0.wall } })
    }
    /// Time passes: both arms move.
    func advance(_ seconds: TimeInterval) {
        state.withLock { $0.continuous += seconds; $0.wall += seconds }
    }
    /// The wall clock is set; the continuous clock does not move.
    func setWall(by seconds: TimeInterval) {
        state.withLock { $0.wall += seconds }
    }
}

/// Answers 401 for a handle in `rejected`, 200 otherwise.
private final class HandleStub: URLProtocol, @unchecked Sendable {
    static let rejected = OSAllocatedUnfairLock<Set<String>>(initialState: [])
    static let seen = OSAllocatedUnfairLock<[String]>(initialState: [])
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let handle = request.value(forHTTPHeaderField: "X-TA-Session") ?? ""
        Self.seen.withLock { $0.append(handle) }
        let code = Self.rejected.withLock { $0.contains(handle) } ? 401 : 200
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: nil, headerFields: nil)!,
                            cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data("{}".utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

final class SignInWindowTests: XCTestCase {
    func testCapTripsAtTwelveHoursEvenAfterActivityAtElevenFiftyNine() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        time.advance(SignInWindow.cap - 60)
        XCTAssertNil(authority.check()) // A renewal or a request at 11:59.
        time.advance(59)
        XCTAssertNil(authority.check())
        time.advance(1)
        XCTAssertEqual(authority.check(), .cap)
        XCTAssertFalse(authority.isOpen)
    }

    func testClockSetBackLocksAndCapStillTripsOnContinuousArm() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        time.advance(2 * 3600)
        time.setWall(by: -3600)
        XCTAssertEqual(authority.check(), .clockBack)

        // A change inside the tolerance does not lock, and the cap still trips on the continuous arm.
        let small = FakeSignInClock()
        let window = SignInAuthority(clock: small.clock)
        small.setWall(by: -(SignInWindow.wallTolerance - 1))
        small.advance(SignInWindow.cap - 1)
        XCTAssertNil(window.check())
        small.advance(1)
        XCTAssertEqual(window.check(), .cap)
    }

    /// Each step is inside the tolerance; only the comparison with the stamp sees their sum.
    func testSmallStepsBackAddUp() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        for _ in 0..<2 {
            time.advance(60)
            time.setWall(by: -50)
            XCTAssertNil(authority.check())
        }
        time.advance(60)
        time.setWall(by: -50)
        XCTAssertEqual(authority.check(), .clockBack)
    }

    func testWallClockSetForwardTripsEarly() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        time.setWall(by: SignInWindow.cap)
        XCTAssertEqual(authority.check(), .cap)
    }

    func testUnreadableClockRefuses() {
        let start = SignInWindow.Reading(continuous: 10, wall: Date(timeIntervalSince1970: 1_000))
        for now in [SignInWindow.Reading(continuous: .nan, wall: start.wall),
                    SignInWindow.Reading(continuous: 11, wall: Date(timeIntervalSince1970: .nan)),
                    SignInWindow.Reading(continuous: 9, wall: start.wall)] {
            var window = SignInWindow(signedIn: start)
            XCTAssertNotNil(window.check(now))
        }
    }

    func testAwayLockAfterFiveMinutesWithNoTimer() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        authority.enteredBackground()
        time.advance(SignInWindow.away)
        XCTAssertEqual(authority.becameActive(), .away)
        XCTAssertFalse(authority.isOpen)
    }

    func testGraceSurvivesQuickBackgroundAndRestartsAwayOnNextTrip() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        for _ in 0..<2 {
            authority.enteredBackground()
            time.advance(SignInWindow.away - 1)
            XCTAssertNil(authority.becameActive())
            time.advance(60)
        }
        XCTAssertTrue(authority.isOpen)
    }

    func testRunningTurnDoesNotResetAwayStamp() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        authority.enteredBackground()
        for _ in 0..<4 {
            time.advance(60)
            XCTAssertNil(authority.check()) // The turn goes on signing in the background,
            authority.enteredBackground() // and a repeated notice keeps the first stamp.
        }
        time.advance(60)
        XCTAssertEqual(authority.check(), .away)
    }

    func testSigningRefusedAndHandlerCalledOnceAfterCap() throws {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        let calls = OSAllocatedUnfairLock<[SignInExpiry]>(initialState: [])
        authority.onExpiry { reason in calls.withLock { $0.append(reason) } }
        let session = NativeSession(port: 1, signer: .init(), challenge: "cap", process: Process(),
                                    input: Pipe().fileHandleForWriting, authority: authority)
        defer { session.close() }
        let request = URLRequest(url: session.base.appending(path: "assistants"))
        XCTAssertNotNil(try session.signed(request).value(forHTTPHeaderField: "X-TA-Signature"))
        time.advance(SignInWindow.cap)
        for _ in 0..<2 {
            XCTAssertThrowsError(try session.signed(request)) { XCTAssertEqual($0 as? SignInExpiry, .cap) }
        }
        XCTAssertEqual(calls.withLock { $0 }, [.cap])
    }
}

final class SessionRecoveryTests: XCTestCase {
    private final class Box: Sendable {
        let handle = OSAllocatedUnfairLock(initialState: "old")
        let renewals = OSAllocatedUnfairLock(initialState: 0)
        let refusals = OSAllocatedUnfairLock(initialState: 0)
    }

    private func transport(_ box: Box, renewTo next: String, accepts: Bool = true) -> SessionTransport {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [HandleStub.self]
        let transport = SessionTransport(configuration: config)
        transport.recover(with: .init(
            handle: { box.handle.withLock { $0 } },
            resign: { request in
                var request = request
                request.setValue(box.handle.withLock { $0 }, forHTTPHeaderField: "X-TA-Session")
                return request
            },
            renew: { _ in
                box.renewals.withLock { $0 += 1 }
                if accepts { box.handle.withLock { $0 = next } }
                return accepts
            },
            refuse: { box.refusals.withLock { $0 += 1 } }))
        return transport
    }

    private func request(_ handle: String) -> URLRequest {
        var request = URLRequest(url: URL(string: "http://127.0.0.1:1/api/assistants")!)
        request.setValue(handle, forHTTPHeaderField: "X-TA-Session")
        return request
    }

    /// The handles sent, the renewals and the refusals of one request that is signed with "old".
    private func run(rejected: Set<String>, accepts: Bool = true) async throws -> (code: Int?, seen: [String], renewals: Int, refusals: Int) {
        HandleStub.rejected.withLock { $0 = rejected }
        HandleStub.seen.withLock { $0 = [] }
        let box = Box()
        let (_, response) = try await transport(box, renewTo: "new", accepts: accepts).data(for: request("old"))
        return ((response as? HTTPURLResponse)?.statusCode, HandleStub.seen.withLock { $0 },
                box.renewals.withLock { $0 }, box.refusals.withLock { $0 })
    }

    func testUnauthorizedIsRetriedOnceAndNeverMore() async throws {
        let renewed = try await run(rejected: ["old"])
        XCTAssertEqual(renewed.code, 200)
        XCTAssertEqual(renewed.seen, ["old", "new"])
        XCTAssertEqual([renewed.renewals, renewed.refusals], [1, 0])

        let twice = try await run(rejected: ["old", "new"])
        XCTAssertEqual(twice.code, 401)
        XCTAssertEqual(twice.seen, ["old", "new"], "one retry, no second renewal")
        XCTAssertEqual([twice.renewals, twice.refusals], [1, 1])

        let declined = try await run(rejected: ["old"], accepts: false)
        XCTAssertEqual(declined.code, 401)
        XCTAssertEqual(declined.seen, ["old"], "no retry without a new handle")
        XCTAssertEqual([declined.renewals, declined.refusals], [1, 1])
    }

    func testRequestSignedBeforeRenewalIsSentWithCurrentHandle() async throws {
        HandleStub.rejected.withLock { $0 = [] }
        HandleStub.seen.withLock { $0 = [] }
        let box = Box()
        let client = transport(box, renewTo: "unused")
        box.handle.withLock { $0 = "renewed" } // Another request renewed in between.
        let (_, response) = try await client.bytes(for: request("old"))
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)
        XCTAssertEqual(HandleStub.seen.withLock { $0 }, ["renewed"])
        XCTAssertEqual(box.renewals.withLock { $0 }, 0)
    }
}

@MainActor final class MacSessionCapTests: XCTestCase {
    private func session(_ time: FakeSignInClock) -> NativeSession {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [HandleStub.self]
        return NativeSession(port: 1, signer: .init(), challenge: "mac", process: Process(), input: Pipe().fileHandleForWriting,
                             configuration: config, authority: SignInAuthority(clock: time.clock))
    }

    func testMacSessionGateLocksAtCap() async throws {
        let time = FakeSignInClock()
        let gate = SessionGate()
        gate.start(session(time), owner: nil)
        time.advance(SignInWindow.cap - 1)
        gate.checkExpiry()
        XCTAssertNotNil(gate.store)
        time.advance(1)
        gate.checkExpiry()
        XCTAssertNil(gate.store)
        XCTAssertNil(gate.session)
        XCTAssertEqual(gate.error, SignInExpiry.cap.message)

        // With no timer, the signature itself trips the cap and the gate locks.
        let later = FakeSignInClock()
        let signing = session(later)
        gate.start(signing, owner: nil)
        later.advance(SignInWindow.cap)
        XCTAssertThrowsError(try signing.signed(URLRequest(url: signing.base.appending(path: "assistants"))))
        for _ in 0..<100 where gate.store != nil { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertNil(gate.store)
        XCTAssertNil(gate.session)
    }
}
