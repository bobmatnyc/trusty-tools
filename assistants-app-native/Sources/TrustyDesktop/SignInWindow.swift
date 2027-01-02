import Foundation
import os

/// Why: the sign-in cap and the away lock must hold while the device sleeps and when its
/// wall clock is set back (#13125 B-3).
/// What: two readings per check. `continuous` counts sleep and no wall-clock change moves it;
/// only differences between its readings mean anything.
/// Test: `testClockSetBackLocksAndCapStillTripsOnContinuousArm`.
struct SignInClock: Sendable {
    var continuous: @Sendable () -> TimeInterval
    var wall: @Sendable () -> Date

    private static let origin = ContinuousClock.now
    /// ContinuousClock counts sleep, as the clock of the gateway's cap does; SuspendingClock would stop.
    static let live = SignInClock(continuous: {
        let elapsed = origin.duration(to: ContinuousClock.now).components
        return Double(elapsed.seconds) + Double(elapsed.attoseconds) * 1e-18
    }, wall: { Date() })
}

/// Why a signed-in window ended. `locked`: ended on purpose. `refused`: the gateway declined the session.
enum SignInExpiry: LocalizedError, Equatable, Sendable {
    case cap, away, clockBack, locked, refused

    /// The saved conversations go too: they are twelve hours old, or their age is no longer known.
    var endsSaved: Bool { self == .cap || self == .clockBack }

    var errorDescription: String? { message }

    var message: String {
        switch self {
        case .cap: "Signed out after 12 hours. Unlock again to continue."
        case .away: "Locked after 5 minutes away."
        case .clockBack: "Locked because the clock changed. Unlock again to continue."
        case .locked: "Locked."
        case .refused: "The Mac ended this session. Unlock again to continue."
        }
    }
}

/// Why: the gateway cannot see how old the last Face ID is, so the client must refuse to sign
/// once it is too old (#13125 B-3).
/// What: the pure rules. Every check compares with the sign-in stamp, never with the previous
/// check, so small clock changes cannot add up. Elapsed time is the larger of the two arms; a
/// clock set forward trips early, which fails safe. No request moves `signedIn` or `awaySince`.
/// Test: `testCapTripsAtTwelveHoursEvenAfterActivityAtElevenFiftyNine`,
/// `testClockSetBackLocksAndCapStillTripsOnContinuousArm`, `testAwayLockAfterFiveMinutesWithNoTimer`,
/// `testUnreadableClockRefuses`.
struct SignInWindow: Equatable, Sendable {
    static let cap: TimeInterval = 12 * 60 * 60
    static let away: TimeInterval = 5 * 60
    /// Network time sync may set the wall clock back this far without a lock.
    static let wallTolerance: TimeInterval = 120

    struct Reading: Equatable, Sendable {
        var continuous: TimeInterval
        var wall: Date
    }

    let signedIn: Reading
    private(set) var highWater: Date
    private(set) var awaySince: Reading?

    init(signedIn: Reading) {
        self.signedIn = signedIn
        highWater = signedIn.wall
    }

    /// Nil while the window is open. The limits are `<` comparisons, so a NaN on either arm refuses.
    mutating func check(_ now: Reading) -> SignInExpiry? {
        let ran = now.continuous - signedIn.continuous
        let wallRan = now.wall.timeIntervalSince(signedIn.wall)
        // Set back since an earlier check, or since the stamp itself.
        if ran < 0 || now.wall < highWater.addingTimeInterval(-Self.wallTolerance) || wallRan < ran - Self.wallTolerance {
            return .clockBack
        }
        guard ran < Self.cap, wallRan < Self.cap else { return .cap }
        if let away = awaySince,
           !(now.continuous - away.continuous < Self.away && now.wall.timeIntervalSince(away.wall) < Self.away) {
            return .away
        }
        highWater = max(highWater, now.wall)
        return nil
    }

    /// Stamps the start of an away period; a second background or device lock keeps the first stamp.
    mutating func leave(_ now: Reading) {
        if awaySince == nil { awaySince = now }
    }

    mutating func returned() { awaySince = nil }
}

/// Why: a lock or the end of the app drops the window, and the saved conversations must still go after
/// twelve hours (#13125 A-2).
/// What: keeps the time of the last Face ID or Mac sign-in in a file beside the saved conversations.
/// While no window is open, `discardIfStale` deletes every saved conversation unless that time is
/// readable, not in the future, and less than twelve hours old. Drafts and the unsent message stay.
/// Test: `testSavedConversationsNeedAFreshSignIn`, `testConversationsGoTwelveHoursAfterASignInThatAnEarlierLockEnded`.
struct SignInRecord: Sendable {
    let root: URL
    /// The Keychain service of the transcript keys that `discard` deletes (#14728).
    let service: String
    private let wall: @Sendable () -> Date
    var file: URL { root.appending(path: "TrustyConversationCache/signed-in") }

    /// Deletes the saved conversations under a root and their keys in a Keychain service.
    typealias Discard = @Sendable (URL, String) -> Void
    /// The one that the app uses. Only a test gives another one, which leaves the Keychain alone.
    static let deleteSaved: Discard = { ConversationCache.discardTranscripts(root: $0, service: $1) }
    private let discardSaved: Discard

    init(clock: SignInClock = .live, root: URL = .cachesDirectory, service: String = ConversationCache.defaultService,
         discardSaved: @escaping Discard = SignInRecord.deleteSaved) {
        self.root = root
        self.service = service
        self.discardSaved = discardSaved
        wall = clock.wall
    }

    /// Called after a successful sign-in only. Old conversations go first, because the new time would hide their age.
    func signedIn() {
        discardIfStale()
        // A failed write leaves an older time or none, and both delete earlier.
        try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? Data(String(wall().timeIntervalSince1970).utf8).write(to: file, options: .atomic)
    }

    func discardIfStale() {
        let stored = (try? Data(contentsOf: file)).flatMap { Double(String(decoding: $0, as: UTF8.self)) }
        // A NaN fails both comparisons, so it deletes too.
        if let stored {
            let age = wall().timeIntervalSince1970 - stored
            if age >= 0, age < SignInWindow.cap { return }
        }
        discard()
    }

    func discard() { discardSaved(root, service) }
}

/// Why: the check must run inside the signing path so no caller can skip it (#13125 B-3.1).
/// What: one signed-in window, shared by the gate and its session across threads. The first
/// failed check ends the window for good and calls the expiry handler once; only a new Face ID
/// makes a new authority. A timer may call `check()`, but the check before each signature is the guard.
/// Test: `testSigningRefusedAndHandlerCalledOnceAfterCap`, `testMacSessionGateLocksAtCap`.
final class SignInAuthority: Sendable {
    private struct State: Sendable {
        var window: SignInWindow
        /// Why the window ended; nil while it is open. The first reason stays.
        var ended: SignInExpiry?
        /// The iPhone is locked; the window stays open and signs nothing (#13125).
        var locked = false
    }
    private let clock: SignInClock
    private let state: OSAllocatedUnfairLock<State>
    private let handler = OSAllocatedUnfairLock<(@Sendable (SignInExpiry) -> Void)?>(initialState: nil)

    /// Stamps the sign-in now; create it right after Face ID or sign-in succeeds.
    init(clock: SignInClock = .live) {
        self.clock = clock
        let stamp = SignInWindow.Reading(continuous: clock.continuous(), wall: clock.wall())
        state = OSAllocatedUnfairLock(initialState: State(window: SignInWindow(signedIn: stamp)))
    }

    func onExpiry(_ body: @escaping @Sendable (SignInExpiry) -> Void) {
        handler.withLock { $0 = body }
    }

    private var now: SignInWindow.Reading { .init(continuous: clock.continuous(), wall: clock.wall()) }

    var isOpen: Bool { state.withLock { $0.ended == nil } }
    var isAway: Bool { state.withLock { $0.window.awaySince != nil } }
    /// The clock that counts sleep; only differences mean anything.
    var uptime: TimeInterval { clock.continuous() }

    /// Nil while open, else the reason. On the first failure the window closes and the handler runs.
    @discardableResult
    func check() -> SignInExpiry? {
        let (reason, fresh) = state.withLock { state -> (SignInExpiry?, Bool) in
            if let ended = state.ended { return (ended, false) }
            // Read under the lock, so a slower thread never brings an older reading.
            let found = state.window.check(self.now)
            state.ended = found
            return (found, found != nil)
        }
        if let reason, fresh {
            let body = handler.withLock { $0 }
            handler.withLock { $0 = nil } // It holds this object.
            body?(reason)
        }
        return reason
    }

    /// Throws the expiry instead of letting a signature happen. A locked device refuses too, and keeps the window.
    func signing<T>(_ body: () throws -> T) throws -> T {
        if let reason = check() { throw reason }
        try requireUnlocked()
        return try body()
    }

    /// No `SignInExpiry`: the window is still open, so the refusal must not end the session.
    func requireUnlocked() throws {
        if state.withLock({ $0.locked }) { throw ChatError("Unlock this device to continue.") }
    }

    func enteredBackground() {
        let reading = now
        state.withLock { $0.window.leave(reading) }
    }

    /// Stamps the away time as a move to the background does, and refuses every signature until `becameActive`.
    /// Only the iPhone app calls it.
    /// Test: `testADeviceLockSignsNothingAndKeepsTheFirstStamp`.
    func deviceLocked() {
        let reading = now
        state.withLock {
            $0.window.leave(reading)
            $0.locked = true
        }
    }

    /// Checks the away time first; a quick return keeps the window and clears the away stamp and the device lock.
    func becameActive() -> SignInExpiry? {
        if let reason = check() { return reason }
        state.withLock {
            $0.window.returned()
            $0.locked = false
        }
        return nil
    }

    /// Ends the window on purpose (lock); the handler does not run.
    func end() {
        state.withLock { if $0.ended == nil { $0.ended = .locked } }
        handler.withLock { $0 = nil }
    }
}
