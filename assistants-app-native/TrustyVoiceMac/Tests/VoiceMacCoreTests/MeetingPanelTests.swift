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

    @Test func aConversationHasNoMeetingPanel() {
        rig.app.switchView(to: .full)
        let isTaken = rig.app.desk.take(.conversation) { _ in }
        full(covered: true)
        #expect(isTaken && !rig.app.needsMeetingPanel)
    }
}
