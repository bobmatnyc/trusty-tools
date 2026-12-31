import ConversationTester
import MeetingTester
import Observation
import SwiftUI
import VoiceMacCore

/// Why: both testers live as long as the app, and the shown one stays when the user looks at another part of Full.
/// What: the state of the conversation and the model of the meeting. `FullSection` says which of them is shown.
/// Test: by hand on a Mac.
@MainActor @Observable final class BetaTesters {
    private(set) var conversation = ConversationState()
    let meeting: MeetingTesterModel
    /// The remembered voices, for the text of a meeting only.
    let voices: MeetingVoices

    /// What a tester needs beyond `app`, such as an engine, comes as one more argument here.
    init(app: DictationController, live: PreviewEngine) {
        meeting = MeetingTesterModel(desk: app.desk, usesAppleSpeech: { app.usesAppleSpeech }, copyText: { app.copy($0, done: $1) },
                                     live: live)
        voices = MeetingVoices(text: meeting.text)
    }

    /// #14807: the conversation model takes the place of this function. Until then no button is silent, and nothing opens the microphone.
    func act(_ action: ConversationAction) {
        conversation.phase = .error("This build has no connection to your assistant yet")
    }
}

/// The page of a mode under "Beta" in Full: things to try. Mini does not have them.
struct BetaView: View {
    let testers: BetaTesters
    let shown: BetaTester

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            switch shown {
            case .conversation: ConversationView(state: testers.conversation) { testers.act($0) }
            case .meeting: MeetingTesterView(model: testers.meeting, voices: testers.voices)
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(nsColor: .textBackgroundColor))
    }
}
