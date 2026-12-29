import ConversationTester
import MeetingTester
import Observation
import SwiftUI
import VoiceMacCore

/// Why: both testers live as long as the app, and the shown one stays when the user looks at another part of Full.
/// What: the two models and which of them is shown.
/// Test: by hand on a Mac.
@MainActor @Observable final class BetaTesters {
    var shown = BetaTester.conversation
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

/// The Beta section of Full: things to try. Mini and the menu bar do not have it.
struct BetaView: View {
    @Bindable var testers: BetaTesters

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 12) {
                Picker("Tester", selection: $testers.shown) {
                    ForEach(BetaTester.allCases, id: \.self) { Text($0.name).tag($0) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                Text("Beta: to try, not finished.").font(.callout).foregroundStyle(.secondary)
            }
            Divider()
            switch testers.shown {
            case .conversation: ConversationTesterView(model: testers.conversation)
            case .meeting: MeetingTesterView(model: testers.meeting, voices: testers.voices)
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(nsColor: .textBackgroundColor))
    }
}
