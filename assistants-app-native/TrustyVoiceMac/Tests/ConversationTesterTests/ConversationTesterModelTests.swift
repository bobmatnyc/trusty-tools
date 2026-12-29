import Testing
import VoiceMacCore
@testable import ConversationTester

@MainActor struct ConversationTesterModelTests {
    @Test func aNewTesterLeavesTheMicrophoneAlone() {
        let desk = MicrophoneDesk(), model = ConversationTesterModel(desk: desk)
        #expect(desk.holder == nil && model.desk === desk)
    }
}
