import ConversationTester
import MeetingTester
import Observation
import SwiftUI
import VoiceMacCore

/// Why: both testers live as long as the app, and the shown one stays when the user looks at another part of Full.
/// What: the two models. `FullSection` says which of them is shown.
/// Test: by hand on a Mac.
@MainActor @Observable final class BetaTesters {
    let conversation: ConversationTesterModel
    let meeting: MeetingTesterModel
    /// The remembered voices, for the text of a meeting only.
    let voices: MeetingVoices

    /// What a tester needs beyond `app`, such as an engine, comes as one more argument here.
    init(app: DictationController, live: PreviewEngine) {
        conversation = ConversationTesterModel(desk: app.desk) { app.copy($0, done: $1) }
        meeting = MeetingTesterModel(desk: app.desk, usesAppleSpeech: { app.usesAppleSpeech }, copyText: { app.copy($0, done: $1) },
                                     live: live)
        voices = MeetingVoices(text: meeting.text)
    }
}

/// The page of a mode under "Beta" in Full: things to try. Mini does not have them.
struct BetaView: View {
    let testers: BetaTesters
    let shown: BetaTester

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            switch shown {
            case .conversation: ConversationTesterView(model: testers.conversation)
            case .meeting: MeetingTesterView(model: testers.meeting, voices: testers.voices)
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(nsColor: .textBackgroundColor))
    }
}
