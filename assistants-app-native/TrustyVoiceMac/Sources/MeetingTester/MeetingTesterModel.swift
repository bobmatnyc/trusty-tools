import Observation
import VoiceMacCore

/// The meeting tester: it captures a meeting as text.
/// It takes the microphone at `desk` before it opens it, and gives it back after it is closed.
@MainActor @Observable public final class MeetingTesterModel {
    @ObservationIgnored let desk: MicrophoneDesk

    public init(desk: MicrophoneDesk) { self.desk = desk }
}
