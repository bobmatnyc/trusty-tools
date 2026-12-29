import Foundation
import Observation
import TrustyVoiceKit

/// Why: the package allows one user of the microphone at a time, and the app has three modes.
/// What: all modes. A start of dictation or conversation first stops the other, a change of the tab stops the
/// one that it hides, and both stop when the app leaves the screen. A meeting goes on in all these cases. While
/// it runs, the other two do not start; its own start stops them.
/// Creating it opens nothing and asks for no permission.
/// Test: `AppModelTests`
@MainActor @Observable
final class AppModel {
    enum Mode { case dictation, conversation, meetings }
    /// A page that covers the tabs.
    enum Page: Hashable { case mac, about, audioLog, transcript(Recording.ID) }

    /// The open pages, the last one on the screen. Every page is in here, so that `speakAgain` can close them.
    var pages: [Page] = []

    /// The tab on the screen. In a hidden tab only a meeting goes on; its bar is above all tabs.
    var mode = Mode.dictation {
        didSet {
            guard mode != oldValue else { return }
            // The line about the audio device belongs to the mode that listened. A meeting still listens.
            if !meeting.microphone.state.isRunning { route.forgetChange() }
            Task {
                switch oldValue {
                case .dictation: await dictation.stop(because: "another tab was opened")
                case .conversation: await conversation.stop(because: "another tab was opened")
                case .meetings: break
                }
            }
        }
    }
    /// The language in which the app listens and speaks.
    let language: String
    let dictation: DictationModel
    let conversation: ConversationModel
    let meeting: MeetingModel
    let route: AudioRoute
    let comparison: MarinComparison
    let log = AudioLog()

    init(dictation: any DictationService, conversation: any ConversationService,
         replies: any ReplySource, voice: AnswerVoice? = nil, meeting: MeetingModel, route: AudioRoute, language: String,
         comparison: MarinComparison? = nil, defaults: UserDefaults = .standard) {
        self.language = language
        self.dictation = DictationModel(service: dictation)
        self.conversation = ConversationModel(service: conversation, replies: replies, voice: voice, defaults: defaults)
        self.meeting = meeting
        self.route = route
        let comparison = comparison ?? MarinComparison()
        self.comparison = comparison
        self.dictation.microphone.beforeStart = { [conversation = self.conversation] in
            comparison.stop()
            meeting.stopPlaying()
            await conversation.stop(because: "dictation was started")
        }
        self.conversation.microphone.beforeStart = { [dictation = self.dictation] in
            comparison.stop()
            meeting.stopPlaying()
            await dictation.stop(because: "a conversation was started")
        }
        meeting.microphone.beforeStart = { [dictation = self.dictation, conversation = self.conversation] in
            comparison.stop()
            meeting.stopPlaying()
            await dictation.stop(because: "a meeting was started")
            await conversation.stop(because: "a meeting was started")
        }
        let runs = [self.dictation.microphone, self.conversation.microphone, meeting.microphone]
        for run in runs.prefix(2) {
            run.refusal = { meeting.microphone.state.isRunning ? MeetingIsRunning() : nil }
        }
        meeting.mayPlay = { !runs.contains { $0.state.isRunning } }
        comparison.isAllowed = { [marin = self.conversation.marin] in marin.isOn && !runs.contains { $0.state.isRunning } }
        comparison.beforePlaying = { meeting.stopPlaying() }
        for run in runs {
            run.whenChanged = { route.follow($0) }
            run.whenReleased = { for other in runs where other !== run { other.clearDoubt() } }
        }
        meeting.microphone.whenChanged = { [weak self] state in
            route.follow(state)
            // A meeting can end while another tab is open.
            if !state.isRunning, self?.mode != .meetings { route.forgetChange() }
        }
        route.note = { [log] in log.note($0, names: $1) }
        for (run, name) in zip(runs, ["Dictation", "Conversation", "Meeting"]) {
            run.note = { [log] in log.note("\(name). \($0)") }
        }
    }

    /// Speech is recognised on the device only. Without a `link` only the Apple voice speaks.
    convenience init(locale: Locale = SpeechLanguage.current(), replies: any ReplySource, link: AssistantLink? = nil) {
        let store = MeetingStore()
        let recognizer = AppleSpeechRecognizer(locale: locale).onDeviceOnly()
        let apple = AppleSpeechSource(locale: locale), voice = link.map {
            AnswerVoice(apple: apple, link: $0, controls: { .saved(in: .standard) })
        }
        self.init(dictation: Dictation(recognizer: recognizer),
                  conversation: VoiceConversation(recognizer: recognizer, speech: voice ?? apple,
                                                  turnSilence: ConversationModel.turnSilence,
                                                  keepsReply: { SpokenApproval.matches($0) }),
                  replies: replies, voice: voice,
                  meeting: MeetingModel(service: MeetingRecorder(store: store), store: store, player: FilePlayer()),
                  route: AudioRoute(), language: SpeechLanguage.name(of: locale),
                  comparison: link.map { link in
                      MarinComparison(speak: { try await link.speak($0, with: $1, receive: $3, isAllowed: $2) })
                  })
    }

    /// The one state that the screen shows for the whole app.
    var microphone: MicrophoneState {
        let states = [dictation.microphone.state, conversation.microphone.state, meeting.microphone.state]
        for state in [MicrophoneState.open, .closing, .opening, .paused, .uncertain] where states.contains(state) { return state }
        return .closed
    }

    /// The microphone is on, but nothing except the wake phrase counts.
    var isWaiting: Bool { microphone == .open && conversation.activity == .waiting }

    /// The messages of all modes, the newest first, for one place that no scrolling moves.
    var notices: [Notice] {
        (dictation.notices + conversation.notices + meeting.notices).sorted { $0.date > $1.date }
    }

    func dismiss(_ notice: Notice) {
        dictation.dismiss(notice)
        conversation.dismiss(notice)
        meeting.dismiss(notice)
    }

    /// Why: the button stands above all tabs, and it can open the microphone of the conversation, whose Stop is in its tab.
    /// What: closes the open pages and shows that tab first, which ends a dictation and keeps its words. A meeting goes on:
    /// the conversation then refuses to start and keeps the button.
    /// Test: `retryFromAnotherTabShowsTheConversation`, `retryClosesAnOpenedPage`, `retryDoesNotEndAMeeting`
    func speakAgain(_ notice: Notice) async {
        guard conversation.notices.contains(where: { $0.id == notice.id && $0.again != nil }) else { return }
        pages = []
        mode = .conversation
        await conversation.speakAgain(notice)
    }

    /// Only a meeting goes on in the background.
    func leaveScreen() async {
        comparison.stop()
        meeting.stopPlaying()
        await dictation.stop(because: "the app left the screen")
        await conversation.leaveScreen()
    }
}

struct MeetingIsRunning: LocalizedError {
    var errorDescription: String? { "A meeting is being recorded. Stop it before you start something else." }
}
