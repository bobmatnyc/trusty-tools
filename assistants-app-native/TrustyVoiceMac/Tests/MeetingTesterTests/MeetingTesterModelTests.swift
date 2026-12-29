import Testing
import VoiceMacCore
@testable import MeetingTester

@MainActor struct MeetingTesterModelTests {
    @Test func aNewTesterLeavesTheMicrophoneAlone() {
        let desk = MicrophoneDesk(), model = MeetingTesterModel(desk: desk)
        #expect(desk.holder == nil && model.desk === desk)
    }
}
