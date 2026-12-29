import Observation
import VoiceMacCore

/// The conversation tester: it reads the words of the user back, as in a conversation.
/// It takes the microphone at `desk` before it opens it, and gives it back after it is closed.
@MainActor @Observable public final class ConversationTesterModel {
    @ObservationIgnored let desk: MicrophoneDesk

    public init(desk: MicrophoneDesk) { self.desk = desk }
}
