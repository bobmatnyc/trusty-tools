import Foundation
import Testing
@testable import VoiceMacCore

@MainActor struct MeetingPanelTests {
    private let rig = Rig()

    private func full(inDock: Bool = false, hidden: Bool = false, onThisSpace: Bool = true, covered: Bool = false) {
        rig.app.fullIs(inDock: inDock, hidden: hidden, onThisSpace: onThisSpace, hasKeyboard: false, covered: covered)
    }

    @Test func aMeetingThatNobodySeesHasItsPanel() {
        rig.app.switchView(to: .full)
        #expect(!rig.app.needsMeetingPanel, "no meeting")
        let isTaken = rig.app.desk.take(.meeting) { _ in }
        #expect(isTaken && !rig.app.needsMeetingPanel, "Full is on the screen")
        full(covered: true)
        #expect(rig.app.needsMeetingPanel, "covered")
        full()
        #expect(!rig.app.needsMeetingPanel)
        full(onThisSpace: false)
        #expect(rig.app.needsMeetingPanel, "another Space")
        full(inDock: true)
        #expect(rig.app.needsMeetingPanel)
        full(hidden: true)
        #expect(rig.app.needsMeetingPanel)
        #expect(!rig.app.isMiniVisible, "Mini stays away")
        full()
        #expect(!rig.app.needsMeetingPanel)
        full(covered: true)
        rig.app.desk.giveBack(.meeting)
        #expect(!rig.app.needsMeetingPanel, "the meeting ended")
    }

    @Test func theRememberedPlaceIsUsedOnlyWhereAScreenHasIt() {
        let size = CGSize(width: 200, height: 40), main = CGRect(x: 0, y: 0, width: 1_440, height: 875)
        let second = CGRect(x: 1_440, y: 0, width: 1_920, height: 1_055), corner = CGPoint(x: 1_224, y: 819)
        func origin(_ remembered: CGPoint?, _ screens: [CGRect]) -> CGPoint {
            MeetingPanelPlace.origin(remembered: remembered, size: size, screens: screens, main: main)
        }
        let there = CGPoint(x: 2_000, y: 500)
        #expect(origin(nil, [main]) == corner)
        #expect(origin(there, [main, second]) == there)
        #expect(origin(there, [main]) == corner, "that display is gone")
        #expect(origin(CGPoint(x: 1_340, y: 500), [main]) == corner, "only a part of it would be on the screen")
    }

    @Test func aConversationHasNoMeetingPanel() {
        rig.app.switchView(to: .full)
        let isTaken = rig.app.desk.take(.conversation) { _ in }
        full(covered: true)
        #expect(isTaken && !rig.app.needsMeetingPanel)
    }
}
