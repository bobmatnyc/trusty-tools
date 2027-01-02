import Foundation
import Testing
@testable import ConversationTester
@testable import VoiceMacCore

/// When the session with the assistant ends without a running conversation, and when it stays.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct ConversationSessionTests {
    @MainActor private final class Heard { var all: [TesterEnd] = [] }
    private let rig = LiveRig()

    private var leaves: [String] { rig.link.calls.filter { $0.hasPrefix("leave") } }

    /// For what must not happen: time for everything that was started.
    private func letOthersRun() async { try? await Task.sleep(for: .milliseconds(50)) }

    @Test(arguments: [TesterEnd.asleep, .fullClosed])
    func aLockEndsTheSessionWithoutAConversation(why: TesterEnd) async {
        #expect(rig.phase == .off)
        rig.desk.askToEnd(why)
        // macOS tells a sleep, the dark screen and the lock one after the other.
        rig.desk.askToEnd(.asleep)
        #expect(rig.phase == .locked, "at once")
        await rig.wait { rig.link.state == .locked }
        rig.desk.askToEnd(.asleep)
        await letOthersRun()
        #expect(leaves.count == 1)
        #expect(rig.phase == .locked && rig.model.state.buttons == [.unlock, .removePairing] && rig.model.state.notice == nil)
        rig.model.act(.start)
        #expect(!rig.model.isRunning && !rig.link.calls.contains("open"), "Start needs Touch ID again")
        rig.model.act(.unlock)
        await rig.wait { rig.phase == .off }
        #expect(rig.link.calls.contains("unlock"))
        await rig.begin()
    }

    @Test(arguments: [TesterEnd.asleep, .fullClosed], [false, true])
    func aLockEndsTheSessionWhileAnotherHasTheMicrophone(why: TesterEnd, isDictation: Bool) async {
        let heard = Heard()
        if isDictation {
            rig.desk.isDictating = { true }
        } else {
            let isTaken = rig.desk.take(.meeting) { heard.all.append($0) }
            #expect(isTaken)
        }
        rig.desk.askToEnd(why)
        await rig.wait { rig.link.state == .locked }
        #expect(rig.phase == .locked && leaves.count == 1)
        let expected: [TesterEnd] = isDictation ? [] : [why]
        #expect(heard.all == expected, "the meeting hears of it as before")
        let holder: BetaTester? = isDictation ? nil : .meeting
        #expect(rig.desk.holder == holder)
    }

    @Test(arguments: [TesterEnd.asleep, .fullClosed], [false, true])
    func aLockDuringTheConnectionLeavesNoSession(why: TesterEnd, isPairing: Bool) async {
        let step: LinkState = isPairing ? .approving(characters: "AB12") : .opening
        rig.link.holdsConnection = true
        rig.link.state = isPairing ? .offered(address: "mac.example") : .locked
        rig.model.act(isPairing ? .pair : .unlock)
        await rig.wait { rig.link.state == step }
        rig.desk.askToEnd(why)
        rig.link.holdsConnection = false
        await rig.wait { rig.link.connections == 1 }
        await letOthersRun()
        #expect(rig.link.state == .locked && rig.phase == .locked && rig.model.state.notice == nil)
    }

    /// The button was pressed, and the lock came before Touch ID was asked for.
    @Test func aLockJustBeforeTheConnectionAsksForNothing() async {
        rig.link.state = .locked
        rig.model.act(.unlock)
        rig.desk.askToEnd(.asleep)
        await letOthersRun()
        #expect(rig.link.calls.isEmpty && rig.phase == .locked)
        rig.model.act(.unlock)
        await rig.wait { rig.phase == .off }
    }

    /// The lock would close the request for the end.
    @Test func aLockRightAfterAStopWaitsForTheEndAtTheGateway() async {
        await rig.begin()
        rig.link.service.holdsEnd = true
        rig.model.act(.stop)
        await rig.wait { !rig.model.isRunning && rig.link.service.calls.last == "end id-1" }
        rig.desk.askToEnd(.asleep)
        await letOthersRun()
        #expect(leaves.isEmpty && rig.phase == .locked)
        rig.model.act(.start)
        #expect(!rig.model.isRunning, "nothing uses the session any more")
        rig.link.service.holdsEnd = false
        await rig.wait { rig.link.state == .locked }
        #expect(leaves == ["leave after end id-1"])
    }

    @Test func aRunningConversationLeavesOnce() async {
        await rig.begin()
        for why in [TesterEnd.asleep, .asleep, .fullClosed] { rig.desk.askToEnd(why) }
        await rig.model.waitUntilFinished()
        rig.desk.askToEnd(.asleep)
        await letOthersRun()
        #expect(leaves == ["leave after end id-1"] && rig.phase == .locked)
    }

    @Test func aStopAndTheShortcutKeepTheSession() async {
        await rig.begin()
        rig.model.act(.stop)
        await rig.wait { !rig.model.isRunning && rig.desk.holder == nil }
        rig.desk.askToEnd(.shortcut)
        rig.desk.askToEnd(.fullAway)
        await letOthersRun()
        #expect(rig.phase == .off && leaves.isEmpty && !rig.link.calls.contains("lock"))
        await rig.begin()
        #expect(!rig.link.calls.contains("unlock"), "without Touch ID")
    }

    @Test(arguments: [LinkState.unpaired, .offered(address: "mac.example"), .locked, .revoked])
    func withoutASessionALockDoesNothing(state: LinkState) async {
        rig.link.state = state
        let page = rig.model.state
        for why in [TesterEnd.asleep, .fullClosed] { rig.desk.askToEnd(why) }
        await letOthersRun()
        #expect(rig.link.calls.isEmpty && rig.link.service.calls.isEmpty)
        #expect(rig.link.state == state && rig.model.state == page)
    }
}
