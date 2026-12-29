import SwiftUI

@main
struct TrustyVoiceApp: App {
    @State private var link: AssistantLink
    @State private var model: AppModel
    @State private var transcripts = TranscriptModel()
    @Environment(\.scenePhase) private var phase

    init() {
        let link = AssistantLink()
        _link = State(initialValue: link)
        _model = State(initialValue: AppModel(replies: AssistantReplies(link: link), link: link))
    }

    var body: some Scene {
        WindowGroup { RootView(model: model, link: link, transcripts: transcripts) }
            .onChange(of: phase) { _, phase in
                // Only `background`: a permission question makes the app inactive for a moment.
                if phase == .background {
                    // Not in a task: iOS may suspend the app as soon as this returns.
                    link.leaveScreen()
                    Task { await model.leaveScreen() }
                }
                if phase == .active { Task { await model.meeting.becameActive() } }
            }
    }
}

/// The bars are outside the navigation, so no other screen of the app covers them. Do not show a screen as a
/// sheet: it would hide a running recording.
struct RootView: View {
    @Bindable var model: AppModel
    let link: AssistantLink
    let transcripts: TranscriptModel

    var body: some View {
        VStack(spacing: 0) {
            MicrophoneBar(state: model.microphone, isWaiting: model.isWaiting, route: model.route, language: model.language)
            MeetingBar(model: model.meeting)
            if model.mode == .conversation { AssistantBar(link: link, showsIssue: model.conversation.notices.isEmpty) }
            NoticeArea(notices: (model.notices + transcripts.notices).sorted { $0.date > $1.date },
                       speakAgain: { notice in Task { await model.speakAgain(notice) } },
                       dismiss: {
                           model.dismiss($0)
                           transcripts.dismiss($0)
                       })
            NavigationStack(path: $model.pages) {
                TabView(selection: $model.mode) {
                    Tab("Dictation", systemImage: "text.cursor", value: AppModel.Mode.dictation) {
                        DictationView(model: model.dictation)
                    }
                    Tab("Conversation", systemImage: "bubble.left.and.bubble.right", value: AppModel.Mode.conversation) {
                        ConversationView(model: model.conversation, link: link)
                    }
                    Tab("Meetings", systemImage: "person.2.wave.2", value: AppModel.Mode.meetings) {
                        MeetingView(model: model.meeting, transcripts: transcripts, showTranscript: { model.pages.append(.transcript($0)) })
                    }
                }
                .navigationDestination(for: AppModel.Page.self) { page($0) }
                .navigationTitle("Trusty Voice")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    NavigationLink(value: AppModel.Page.mac) { Label("Your Mac", systemImage: link.symbol) }
                        .accessibilityLabel("Your Mac: \(link.title)")
                    NavigationLink(value: AppModel.Page.about) { Label("About", systemImage: "info.circle") }
                        .accessibilityLabel("About and licenses")
                }
            }
        }
        .task { await model.meeting.reload() }
        .onChange(of: model.conversation.keepsScreenOn) { _, isOn in UIApplication.shared.isIdleTimerDisabled = isOn }
        .task {
            transcripts.isRecording = { [meeting = model.meeting] in meeting.microphone.state.isRunning }
            await transcripts.cleanUp()
        }
        .onChange(of: model.meeting.microphone.state.isRunning) { _, isRunning in
            if isRunning { transcripts.recordingStarted() }
        }
    }

    @ViewBuilder private func page(_ page: AppModel.Page) -> some View {
        switch page {
        case .mac: PairingView(link: link, marin: model.conversation.marin, comparison: model.comparison)
        case .about: LicensesView()
        case .audioLog: AudioLogView(log: model.log)
        case .transcript(let id):
            if let recording = model.meeting.recordings.first(where: { $0.id == id }) {
                TranscriptView(recording: recording, model: transcripts, isRecording: model.meeting.microphone.state.isRunning)
            }
        }
    }
}
