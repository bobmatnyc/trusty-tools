import AVFAudio
import Foundation
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

@MainActor @Suite(.timeLimit(.minutes(1)))
struct DictationModelTests {
    private let service = FakeDictation()
    private let model: DictationModel

    init() { model = DictationModel(service: service) }

    private func start() async throws {
        let starts = service.stream.starts
        model.start()
        try await until { service.stream.starts > starts }
        service.stream.send(.microphone(isOpen: true))
        try await until { model.microphone.state == .open }
    }

    private func ended(_ text: String, _ error: DictationError? = nil, complete: Bool = true,
                       release: DictationError? = nil) -> DictationEvent {
        .ended(DictationOutcome(text: text, error: error, isComplete: complete, releaseError: release))
    }

    @Test func dictatedWordsFollowTheText() async throws {
        model.text = "Dear Ann,"
        try await start()
        #expect(!model.canEdit)
        service.stream.send(.text("call"))
        service.stream.send(.text("call me"))
        try await until { model.text == "Dear Ann, call me" }
        service.stream.ended = ended("Call me.")
        await model.stop()
        #expect(model.text == "Dear Ann, Call me.")
        #expect(model.canEdit)
        #expect(model.notices.isEmpty)
    }

    @Test func aFailureKeepsTheWordsAndAllowsAnotherStart() async throws {
        try await start()
        service.stream.finish(ended("call", .interrupted, complete: false))
        try await until { model.canEdit }
        #expect(model.text == "call")
        #expect(model.notices.map(\.text) == [DictationError.interrupted.localizedDescription])
        try await start()
        #expect(model.notices.isEmpty)
        await model.stop()
        #expect(model.text == "call")
    }

    @Test func missingWordsAndAMicrophoneThatStaysOpenAreShown() async throws {
        try await start()
        service.stream.ended = ended("call", complete: false, release: .microphoneDidNotStop)
        await model.stop()
        #expect(model.notices.count == 2)
        #expect(model.microphone.state == .uncertain)
        #expect(model.canEdit)
        model.dismiss(model.notices[0])
        #expect(model.notices.count == 1)
    }

    /// The package can tell of the microphone of the dictation before this one.
    @Test func aReleaseFailureShowsEvenWhenThisStartOpenedNothing() async throws {
        service.stream.ended = ended("", release: .microphoneDidNotStop)
        model.start()
        try await until { service.stream.starts == 1 }
        await model.stop()
        #expect(model.notices.map(\.text) == [DictationError.microphoneDidNotStop.localizedDescription])
        #expect(model.microphone.state == .uncertain)
        #expect(model.canEdit)
    }

    @Test func theMicrophoneShowsBeforeItListensAndUntilTheOutcome() async throws {
        try await start()
        #expect(!model.isListening, "no audio yet")
        service.stream.send(.listening)
        try await until { model.isListening }
        service.stream.send(.microphone(isOpen: false))
        service.stream.send(.text("call"))
        try await until { model.text == "call" }
        #expect(model.microphone.state == .open, "only the outcome closes it")
        service.stream.finish(ended("call", release: .microphoneDidNotStop))
        try await until { model.canEdit }
        #expect(model.microphone.state == .uncertain)
        try await start()
        #expect(!model.isListening, "a new start waits for audio again")
        await model.stop()
        #expect(model.microphone.state == .closed)
    }

    @Test func aDeniedPermissionLeadsToSettings() {
        #expect(Notice(DictationError.microphonePermissionDenied).needsSettings)
        #expect(Notice(ConversationError.listening(.speechPermissionDenied)).needsSettings)
        #expect(!Notice(DictationError.interrupted).needsSettings)
    }
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct MicrophoneRunTests {
    @Test func aStopBeforeTheStartOpensNothing() async {
        let run = MicrophoneRun()
        let stream = FakeStream<Int>()
        run.start(open: { try stream.start() }, stop: { stream.stop() }, handle: { _ in }, failed: { _ in })
        #expect(run.state == .opening)
        await run.stop()
        #expect(run.state == .closed)
        #expect(stream.starts == 0)
    }

    /// The stop comes while the package starts, so the first request finds nothing to end.
    @Test func aStopDuringTheStartEndsTheRun() async {
        let run = MicrophoneRun()
        let stream = FakeStream<Int>()
        stream.ended = 0
        run.start(open: {
            Task { await run.stop() }
            while run.state != .closing || stream.stops == 0 { await Task.yield() }
            return try stream.start()
        }, stop: { stream.stop() }, handle: { _ in run.closed(isReleased: true) }, failed: { _ in })
        while run.state.isRunning { await Task.yield() }
        #expect(run.state == .closed)
        #expect(stream.stops == 2)
    }

    @Test func theDoubtLastsUntilACleanRun() async throws {
        let run = MicrophoneRun()
        let stream = FakeStream<Int>()
        // 1: the microphone is open. 2: a clean end. 3: an end without a release.
        func start() {
            run.start(open: { try stream.start() }, stop: { stream.stop() }, handle: { event in
                if event == 1 { run.opened() } else { run.closed(isReleased: event == 2) }
            }, failed: { _ in })
        }
        start()
        try await until { stream.starts == 1 }
        stream.finish(3)
        try await until { !run.state.isRunning }
        #expect(run.state == .uncertain)
        start()
        await run.stop() // Before anything opened.
        #expect(run.state == .uncertain)
        stream.refusal = Refusal()
        start()
        try await until { !run.state.isRunning }
        #expect(run.state == .uncertain, "a refused start")
        stream.refusal = nil
        let starts = stream.starts
        start()
        try await until { stream.starts > starts }
        stream.finish(2)
        try await until { !run.state.isRunning }
        #expect(run.state == .uncertain, "ended before it was open")
        start()
        try await until { stream.starts > starts + 1 }
        stream.send(1)
        try await until { run.state == .open }
        stream.finish(2)
        try await until { !run.state.isRunning }
        #expect(run.state == .closed)
    }

    @Test func anEndWithoutAnOutcomeIsAnError() async throws {
        let run = MicrophoneRun()
        let stream = FakeStream<Int>()
        let failures = Box(0)
        run.start(open: { try stream.start() }, stop: {}, handle: { _ in }, failed: { _ in failures.value += 1 })
        try await until { stream.starts == 1 }
        stream.finish(nil)
        try await until { !run.state.isRunning }
        #expect(run.state == .uncertain)
        #expect(failures.value == 1)
    }
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct AppModelTests {
    private let dictation = FakeDictation()
    private let conversation = FakeConversation()
    private let model: AppModel

    init() {
        model = AppModel(dictation: dictation, conversation: conversation, replies: FakeReplies(),
                         meeting: MeetingModel(service: FakeMeeting(), store: temporaryStore(), player: FakePlayer()),
                         route: AudioRoute(center: NotificationCenter(), read: { "Input: A. Output: B." }), language: "German")
    }

    /// Starts the mode on the screen and lets its microphone open.
    private func listen() async throws {
        if model.mode == .dictation {
            let starts = dictation.stream.starts
            model.dictation.start()
            try await until { dictation.stream.starts > starts }
            dictation.stream.send(.microphone(isOpen: true))
        } else {
            let starts = conversation.stream.starts
            model.conversation.start()
            try await until { conversation.stream.starts > starts }
            conversation.stream.send(.microphone(isOpen: true))
        }
        try await until { model.microphone == .open }
    }

    @Test func aChangeOfTheTabStopsTheHiddenMode() async throws {
        try await listen()
        model.mode = .conversation
        try await until { model.microphone == .closed }
        #expect(dictation.stream.stops == 1)
        try await listen()
        conversation.stream.send(.speaking)
        try await until { model.conversation.activity == .speaking }
        model.mode = .conversation
        for _ in 0..<20 { await Task.yield() }
        #expect(model.microphone == .open, "the same tab again changes nothing")
        model.mode = .dictation
        try await until { model.microphone == .closed }
        #expect(conversation.stream.stops == 1)
        #expect(model.conversation.activity == .idle)
    }

    @Test func messagesOfBothModesAreInOnePlace() async throws {
        dictation.stream.refusal = Refusal()
        conversation.stream.refusal = DictationError.interrupted
        model.dictation.start()
        try await until { model.notices.count == 1 }
        model.conversation.start()
        try await until { model.notices.count == 2 }
        #expect(model.notices.map(\.text) == [DictationError.interrupted.localizedDescription, "Refused"], "the newest first")
        for notice in model.notices { model.dismiss(notice) }
        #expect(model.notices.isEmpty)
    }

    @Test func aCleanRunInTheOtherModeEndsTheDoubt() async throws {
        dictation.stream.ended = .ended(.init(text: "", error: nil, isComplete: true, releaseError: .microphoneDidNotStop))
        try await listen()
        await model.dictation.stop()
        #expect(model.microphone == .uncertain)
        model.mode = .conversation
        conversation.stream.refusal = Refusal()
        model.conversation.start()
        try await until { !model.conversation.notices.isEmpty }
        #expect(model.microphone == .uncertain, "a run that never opened proves nothing")
        conversation.stream.refusal = nil
        try await listen()
        await model.conversation.stop()
        #expect(model.microphone == .closed)
    }

    @Test func nothingStartsBeforeATap() async {
        for _ in 0..<20 { await Task.yield() }
        #expect(dictation.stream.starts == 0)
        #expect(conversation.stream.starts == 0)
        #expect(model.microphone == .closed)
    }

    @Test func aWaitIsVisibleInEachScreenAndEndsWithItsTab() async throws {
        model.mode = .conversation
        try await listen()
        #expect(!model.isWaiting)
        conversation.stream.send(.waiting)
        try await until { model.isWaiting }
        model.mode = .meetings
        try await until { model.microphone == .closed }
        #expect(!model.isWaiting)
        model.mode = .conversation
        for _ in 0..<20 { await Task.yield() }
        #expect(conversation.stream.starts == 1)
    }

    @Test func aStartStopsTheOtherModeFirst() async throws {
        model.dictation.start()
        try await until { dictation.stream.starts == 1 }
        dictation.stream.send(.microphone(isOpen: true))
        try await until { model.microphone == .open }
        model.conversation.start()
        try await until { conversation.stream.starts == 1 }
        #expect(dictation.stream.stops == 1)
        #expect(model.dictation.microphone.state == .closed)
        await model.leaveScreen()
        #expect(conversation.stream.stops >= 1)
        #expect(model.microphone == .closed)
    }
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct AudioRouteTests {
    @Test func onlyAChangeWhileOpenIsMarked() async throws {
        let center = NotificationCenter()
        let name = Box("Speaker")
        let route = AudioRoute(center: center, read: { name.value })
        name.value = "Receiver"
        center.post(name: AVAudioSession.routeChangeNotification, object: nil)
        try await until { route.current == "Receiver" }
        #expect(!route.hasChanged)
        route.follow(.open)
        name.value = "AirPods"
        center.post(name: AVAudioSession.routeChangeNotification, object: nil)
        try await until { route.hasChanged }
        #expect(route.current == "AirPods")
        route.follow(.closed)
        #expect(route.hasChanged, "it stays visible until the next start")
        route.follow(.open)
        #expect(!route.hasChanged)
    }

    private func post(_ reason: AVAudioSession.RouteChangeReason, to center: NotificationCenter) {
        center.post(name: AVAudioSession.routeChangeNotification, object: nil,
                    userInfo: [AVAudioSessionRouteChangeReasonKey: reason.rawValue])
    }

    /// The package releases the session before `ended` when a run ends by an error, so the app still counts the
    /// microphone as open. After a stop the change comes late.
    @Test(arguments: [AVAudioSession.RouteChangeReason.categoryChange, .routeConfigurationChange, .override, .unknown])
    func theShutdownOfTheAppIsNoChangedDevice(reason: AVAudioSession.RouteChangeReason) async throws {
        let center = NotificationCenter()
        let name = Box("Input: iPhone. Output: Receiver."), ports = Box(AudioRoute.Ports()), lines = Box([String]())
        let route = AudioRoute(center: center, read: { name.value }, ports: { ports.value })
        route.note = { change, _ in lines.value.append(change) }
        route.follow(.open)
        name.value = "Input: none. Output: Speaker."
        ports.value.inputs = []
        post(reason, to: center)
        try await until { lines.value.count == 1 }
        #expect(!route.hasChanged, "before the outcome")
        #expect(route.current == "Input: none. Output: Speaker.")
        route.follow(.closed)
        name.value = "Input: none. Output: Receiver."
        post(reason, to: center)
        try await until { lines.value.count == 2 }
        #expect(!route.hasChanged, "after the end")
    }

    @Test func eachChangeIsLoggedWithItsReason() async throws {
        let center = NotificationCenter()
        let name = Box("A"), lines = Box([String]())
        let route = AudioRoute(center: center, read: { name.value })
        route.note = { change, _ in lines.value.append(change) }
        route.follow(.open)
        name.value = "B"
        post(.categoryChange, to: center)
        post(.newDeviceAvailable, to: center)
        try await until { lines.value.count == 2 }
        #expect(!route.hasChanged, "the app's own category")
        name.value = "C"
        post(.oldDeviceUnavailable, to: center)
        try await until { lines.value.count == 3 }
        #expect(route.hasChanged)
        for (line, reason) in zip(lines.value, ["categoryChange", "newDeviceAvailable", "oldDeviceUnavailable"]) {
            #expect(line.contains("reason \(reason), microphone open"))
        }
    }
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct AudioLogTests {
    private let center = NotificationCenter()
    private let name = Box("A")
    private let dictation = FakeDictation()
    private let conversation = FakeConversation()
    private let meeting = FakeMeeting()
    private let model: AppModel

    init() throws {
        let store = temporaryStore()
        try store.confirmNotice()
        model = AppModel(dictation: dictation, conversation: conversation, replies: FakeReplies(),
                         meeting: MeetingModel(service: meeting, store: store, player: FakePlayer()),
                         route: AudioRoute(center: center, read: { [name] in name.value }), language: "German")
    }

    private func converse() async throws {
        let starts = conversation.stream.starts
        model.conversation.start()
        try await until { conversation.stream.starts > starts }
        conversation.stream.send(.microphone(isOpen: true))
        try await until { model.conversation.microphone.state == .open }
    }

    private func change(to route: String) async throws {
        name.value = route
        center.post(name: AVAudioSession.routeChangeNotification, object: nil)
        try await until { model.route.current == route }
    }

    @Test func theLogNamesTheCauseOfEachEnd() async throws {
        model.mode = .conversation
        try await converse()
        await model.conversation.stop()
        #expect(model.log.entries.last?.text == "Conversation. Listening ended: Stop was tapped.")
        try await converse()
        conversation.stream.finish(.ended(.init(error: .listening(.audioDeviceDisconnected))))
        try await until { !model.conversation.microphone.state.isRunning }
        #expect(model.log.entries.last?.text.contains("audioDeviceDisconnected") == true)
        try await converse()
        await model.leaveScreen()
        #expect(model.log.entries.last?.text.contains("the app left the screen") == true)
        try await converse()
        model.mode = .dictation
        try await until { !model.conversation.microphone.state.isRunning }
        #expect(model.log.entries.last?.text.contains("another tab was opened") == true)
        try await converse()
        model.dictation.start()
        try await until { dictation.stream.starts == 1 }
        #expect(model.log.entries.last?.text.contains("dictation was started") == true)
        await model.dictation.stop()
    }

    @Test func theLogHoldsNoSpokenWordsAndStaysShort() async throws {
        try await converse()
        for event in [.text("secret"), .turn(VoiceTurn(text: "secret")),
                      .replyPartFailed(.init(text: "secret", reason: .timedOut)), .text("secret")] as [ConversationEvent] {
            conversation.stream.send(event)
        }
        try await until { model.conversation.liveText == "secret" && !model.conversation.notices.isEmpty }
        await model.conversation.stop()
        #expect(!model.log.entries.isEmpty)
        #expect(!model.log.text.contains("secret"))
        #expect(!AudioLog.name(of: Refusal()).contains("Refused"), "the text of an unknown error is not logged")
        for number in 0...AudioLog.limit { model.log.note("\(number)") }
        #expect(model.log.entries.count == AudioLog.limit)
        #expect(model.log.entries.last?.text == "\(AudioLog.limit)")
    }

    @Test func namesOfDevicesAreOnlyOnTheScreen() async throws {
        try await converse()
        try await change(to: "Input: Ann's AirPods. Output: Ann's AirPods.")
        let entry = try #require(model.log.entries.last)
        #expect(entry.names == "Input: Ann's AirPods. Output: Ann's AirPods.")
        #expect(entry.text.contains("Input MicrophoneBuiltIn, output Speaker."), "the system log gets this text")
        #expect(!entry.line.contains("Ann"))
        #expect(!model.log.text.contains("Ann"))
        await model.conversation.stop()
    }

    @Test func theTextOfASystemErrorIsNotLogged() {
        let error = NSError(domain: "Domain", code: 7, userInfo: [NSLocalizedDescriptionKey: "secret"])
        let cause = DictationError.Cause(error), capture = CaptureError.Cause(error)
        for (error, name) in [
            (error, "Domain 7"),
            (ConversationError.notRunning, "notRunning"),
            (ConversationError.listening(.audioDeviceDisconnected), "listening(audioDeviceDisconnected)"),
            (ConversationError.listening(.recognitionFailed(cause)), "listening(recognitionFailed(Domain 7))"),
            (ConversationError.voiceProcessingUnavailable(cause, sessionRelease: nil), "voiceProcessingUnavailable(Domain 7, none)"),
            (DictationError.capture(.startFailed(capture, sessionRelease: capture)), "capture(startFailed(Domain 7, Domain 7))"),
        ] as [(any Error, String)] {
            #expect(AudioLog.name(of: error) == name)
        }
    }

    @Test func theLineOfOneModeDoesNotShowInAnother() async throws {
        model.mode = .conversation
        try await converse()
        try await change(to: "B")
        #expect(model.route.hasChanged)
        model.mode = .dictation
        #expect(!model.route.hasChanged)
        // Before the mode has begun to stop, so only `forgetChange` can prevent the mark.
        #expect(model.conversation.microphone.state == .open)
        name.value = "C"
        model.route.update(.newDeviceAvailable)
        #expect(model.route.current == "C")
        #expect(!model.route.hasChanged, "the mode that stops marks nothing either")
        try await until { model.microphone == .closed }
    }

    @Test func aMeetingKeepsItsLineInEachTabUntilItEnds() async throws {
        model.mode = .meetings
        model.meeting.start()
        try await until { meeting.stream.starts == 1 }
        meeting.stream.send(.opened)
        try await until { model.microphone == .open }
        try await change(to: "B")
        model.mode = .dictation
        #expect(model.route.hasChanged)
        await model.meeting.stop()
        #expect(!model.route.hasChanged)
    }
}

struct SpeechLanguageTests {
    private let supported = Set(["en-US", "en-GB", "de-AT", "de-DE", "zh-CN", "zh-TW"].map(Locale.init(identifier:)))

    @Test func theFirstPreferredLanguageIsUsed() {
        for (preferred, expected) in [("de-DE", "de-DE"), ("de-AT", "de-AT"), ("de-LU", "de-DE"), ("de", "de-DE"),
                                      ("en-GB", "en-GB"), ("en-IL", "en-US"), ("zh-Hans-SG", "zh-CN"), ("zh-Hant-TW", "zh-TW")] {
            let locale = SpeechLanguage.choose(preferred: [preferred, "en-US"], supported: supported)
            #expect(locale.identifier(.bcp47) == expected, "\(preferred)")
        }
    }

    /// The user's own language stays, so the recognizer refuses it; English is never used in its place.
    @Test func anUnsupportedLanguageIsNamedAsACause() {
        let locale = SpeechLanguage.choose(preferred: ["is-IS", "en-US"], supported: supported)
        #expect(locale.identifier(.bcp47) == "is-IS")
        #expect(Notice(DictationError.recognizerUnavailable).text.contains("language"))
        #expect(Notice(ConversationError.listening(.onDeviceRecognitionUnavailable)).text.contains("language"))
    }
}

struct PrivacyTests {
    @Test func everyLicenseIsInTheApp() throws {
        #expect(try #require(License.trusty.text).contains("Copyright (c) 2026 Bob Matsuoka"))
        #expect(try #require(License.muesli.text).contains("Copyright (c) 2026 Pranav Hari"))
        let fluidAudio = try #require(License.fluidAudio.text)
        #expect(fluidAudio.contains("Apache License"))
        #expect(fluidAudio.contains("END OF TERMS AND CONDITIONS"))
        let fastcluster = try #require(License.fastcluster.text)
        #expect(fastcluster.contains("Daniel Müllner"))
        #expect(fastcluster.contains("Google Inc."))
        #expect(fastcluster.contains("Redistributions in binary form must reproduce"))
        let vbx = try #require(License.vbx.text)
        #expect(vbx.contains("Copyright 2021-2024 BUT Speech@FIT"))
        #expect(vbx.contains("END OF TERMS AND CONDITIONS"))
        for license in License.allCases { #expect(license.text?.isEmpty == false, "\(license.rawValue)") }
    }

    @Test func theSpeakerModelsHaveTheirCredits() throws {
        let credits = try #require(License.modelCredits.text)
        for part in ["pyannote", "WeSpeaker", "BUT Speech@FIT", "Fluid Inference", "https://creativecommons.org/licenses/by/4.0/",
                     "modified versions", "converted the original PyTorch models to Core ML", "without warranties",
                     "Plaquet23", "Wang2023", "Landini2022"] {
            #expect(credits.contains(part), "\(part)")
        }
        #expect(try #require(License.modelNotice.text).contains("# Attribution and license scope"))
        #expect(try #require(License.modelLicense.text).contains("Section 5 -- Disclaimer of Warranties and Limitation of Liability."))
    }

    @Test func theDownloadSaysWhatItNeeds() {
        for part in ["needs a network connection", "Apple sets the size", "asks for the download again", "No sound is sent"] {
            #expect(AppleDownload.text.contains(part), "\(part)")
        }
    }

    @Test func theInfoTextsAreTrueAndOnlyAudioRunsInTheBackground() throws {
        for key in ["NSMicrophoneUsageDescription", "NSSpeechRecognitionUsageDescription"] {
            let text = try #require(Bundle.main.object(forInfoDictionaryKey: key) as? String)
            #expect(text.contains("on this device"))
        }
        let microphone = try #require(Bundle.main.object(forInfoDictionaryKey: "NSMicrophoneUsageDescription") as? String)
        #expect(microphone.contains("Meeting recordings stay on this device until you delete them."))
        #expect(Bundle.main.object(forInfoDictionaryKey: "UIBackgroundModes") as? [String] == ["audio"])
    }

    /// A change of this wording must be on purpose.
    @Test func theMeetingNoticeIsTheApprovedOne() {
        #expect(MeetingNotice.title == "You are about to record other people")
        #expect(MeetingNotice.text == "Tell everyone that you are recording, and record only if they agree. The audio stays on this device until you delete it.")
        #expect(MeetingNotice.confirm == "I understand, record")
    }
}
