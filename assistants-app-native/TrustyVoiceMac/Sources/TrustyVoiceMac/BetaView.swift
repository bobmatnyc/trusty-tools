import ConversationTester
import GatewayLink
import MeetingTester
import Observation
import SwiftUI
import VoiceMacCore

/// Why: both testers live as long as the app, and the shown one stays when the user looks at another part of Full.
/// What: the model of the conversation, with this app as a paired device, and the one of the meeting. `FullSection` says which of them is shown.
/// Test: by hand on a Mac.
@MainActor @Observable final class BetaTesters {
    let conversation: LiveConversation
    let meeting: MeetingTesterModel
    /// The remembered voices, for the text of a meeting only.
    let voices: MeetingVoices

    /// What a tester needs beyond `app`, such as an engine, comes as one more argument here.
    init(app: DictationController, live: PreviewEngine) {
        // It reads the pairing and asks for nothing.
        conversation = LiveConversation(desk: app.desk, link: PairedGateway())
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
            case .conversation:
                ConversationView(state: testers.conversation.state) { testers.conversation.act($0) }
                    // Nothing reports a closed lid.
                    .task {
                        while !Task.isCancelled {
                            testers.conversation.lookForTouchID()
                            try? await Task.sleep(for: .seconds(2))
                        }
                    }
            case .meeting: MeetingTesterView(model: testers.meeting, voices: testers.voices)
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(nsColor: .textBackgroundColor))
    }
}
