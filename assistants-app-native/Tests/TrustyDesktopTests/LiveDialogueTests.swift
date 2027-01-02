import Combine
import AVFoundation
import Speech
import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

@MainActor private func fourChannelFormat(rate: Double) throws -> AVAudioFormat {
    let layout = try XCTUnwrap(AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_DiscreteInOrder | 4))
    return AVAudioFormat(standardFormatWithSampleRate: rate, channelLayout: layout)
}

@MainActor private final class RecognitionFixture: DesktopDictation {
    var simulatedOnset: ContinuousClock.Instant?
    override var detectedVoice: ContinuousClock.Instant? { simulatedOnset }
    override var hasVoiceDetector: Bool { true }
    override var recentVoice: ContinuousClock.Instant? { simulatedOnset ?? super.recentVoice }

    override func cancel() {
        super.cancel()
        deliver = nil
    }

    var processedInput = true
    var file: AVAudioFile?
    var feed: AVAudioNodeTapBlock?
    var deliver: (@MainActor (String?, String?, Bool, String?) -> Void)?

    override func listenForDialogue(_ update: @escaping @MainActor (String?, String?, Bool, String?) -> Void) async throws {
        if let file {
            let recognizer = try XCTUnwrap(SFSpeechRecognizer(locale: Locale(identifier: "en-US")))
            let format = try fourChannelFormat(rate: file.processingFormat.sampleRate)
            feed = try recognitionInput(recognizer: recognizer, format: format, localOnly: true, processedInput: processedInput, update: update)
        }
        deliver = update
    }
}

@Observable @MainActor private final class DialogueState {
    var draft = ""
    var enabled = true
    var muted = false
    var standby = true
    var green = false
    var noted = 0 // #14811
}

@MainActor final class LiveDialogueTests: XCTestCase {
    func testPlaybackDisarmsComposerAndLateWakeEchoCannotActivateIt() async throws {
        let state = DialogueState()
        @Bindable var bindings = state
        let mic = RecognitionFixture()
        let playback = ReplySpeech()
        let control = WakeDialogue(enabled: $bindings.enabled, muted: $bindings.muted,
            wakeOnly: $bindings.standby, acceptingMessage: $bindings.green, parkVoice: {},
            draft: $bindings.draft, available: true, speaking: false, speech: playback,
            submit: { _ in XCTFail("Playback submitted a message") }, report: { _ in }, microphone: mic)
        let host = NSHostingView(rootView: control.environment(\.scenePhase, .active))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(20)) }
        let lateResult = try XCTUnwrap(mic.deliver)
        XCTAssertFalse(state.green)
        playback.toggle("reply", text: "Hey Trusty") { _, _ in try await Task.sleep(for: .seconds(10)) }
        XCTAssertNil(mic.deliver)
        lateResult("Hey Trusty bogus", "Hey Trusty bogus", true, nil)
        try await Task.sleep(for: .milliseconds(100))
        playback.stop()
        lateResult("Hey Trusty bogus", "Hey Trusty bogus", true, nil)
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(20)) }
        let fresh = try XCTUnwrap(mic.deliver)
        fresh("ordinary conversation", nil, false, nil)
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertFalse(state.green)
        XCTAssertEqual(state.draft, "")
        fresh("Hey Trusty", "Hey Trusty", false, nil)
        try await Task.sleep(for: .milliseconds(80))
        XCTAssertTrue(state.green)
    }

    func testAwakeConversationClosesInputUntilPlaybackStops() async throws {
        let model = DialogueState()
        model.standby = false
        @Bindable var bindings = model
        let mic = RecognitionFixture()
        let speech = ReplySpeech()
        let control = WakeDialogue(enabled: $bindings.enabled, muted: $bindings.muted,
            wakeOnly: $bindings.standby, acceptingMessage: $bindings.green, parkVoice: {},
            draft: $bindings.draft, available: true, speaking: false, speech: speech,
            submit: { _ in }, report: { XCTFail($0) }, microphone: mic)
        let host = NSHostingView(rootView: control.environment(\.scenePhase, .active))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(20)) }
        try XCTUnwrap(mic.deliver)("Hey Trusty", "Hey Trusty", false, nil)
        let old = try XCTUnwrap(mic.deliver)
        speech.toggle("r", text: "The train leaves at six") { _, _ in try await Task.sleep(for: .seconds(10)) }
        XCTAssertNil(mic.deliver)
        old("hold on", nil, true, nil)
        try await Task.sleep(for: .milliseconds(80))
        XCTAssertFalse(model.green)
        XCTAssertEqual(model.draft, "")
        XCTAssertEqual(speech.activeID, "r")
        speech.stop()
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(20)) }
        old("late playback", nil, true, nil)
        try XCTUnwrap(mic.deliver)("hold on", nil, false, nil)
        XCTAssertEqual(model.draft, "")

    }

    func testCancellingHandsFreeCaptureMutesAndKeepsPreviousDraft() async throws {
        let model = DialogueState()
        model.draft = "Existing words"
        @Bindable var bindings = model
        let mic = RecognitionFixture()
        let cancel = PassthroughSubject<Void, Never>()
        let control = WakeDialogue(enabled: $bindings.enabled, muted: $bindings.muted,
            wakeOnly: $bindings.standby, acceptingMessage: $bindings.green, parkVoice: {},
            draft: $bindings.draft, available: true, speaking: false, speech: nil,
            submit: { _ in XCTFail("Cancelled speech was sent") }, report: { XCTFail($0) },
            microphone: mic, cancelFromEditor: cancel, noteDictated: { model.noted += 1 })
        let host = NSHostingView(rootView: control.environment(\.scenePhase, .active))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(10)) }
        let deliver = try XCTUnwrap(mic.deliver)
        deliver("Hey Trusty add this", "Hey Trusty add this", false, nil)
        XCTAssertEqual(model.draft, "Existing words")
        cancel.send()
        XCTAssertTrue(model.muted)
        XCTAssertNil(mic.deliver)
        // Long enough for the change to muted to run, which must not add the words again.
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(model.draft, "Existing words add this")
        XCTAssertGreaterThan(model.noted, 0, "#14811: heard words in the box make its next send spoken")
    }

    func testResumeMidMessageSubmitsBothHalvesWithoutAnotherWakeWord() async throws {
        let model = DialogueState()
        @Bindable var bindings = model
        let mic = RecognitionFixture()
        var sent: [String] = []
        let control = WakeDialogue(enabled: $bindings.enabled, muted: $bindings.muted,
            wakeOnly: $bindings.standby, acceptingMessage: $bindings.green, parkVoice: {},
            draft: $bindings.draft, available: true, speaking: false, speech: nil,
            submit: { sent.append($0); model.draft = "" }, report: { XCTFail($0) }, microphone: mic)
        let host = NSHostingView(rootView: control.environment(\.scenePhase, .active))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(10)) }
        try XCTUnwrap(mic.deliver)("Hey Trustee book a table", "Hey Trustee book a table", false, nil)
        XCTAssertEqual(model.draft, "")
        model.muted = true
        for _ in 0..<100 where mic.deliver != nil { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertNil(mic.deliver)
        XCTAssertTrue(sent.isEmpty)
        model.muted = false
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(10)) }
        try XCTUnwrap(mic.deliver)("for two", nil, true, nil)
        for _ in 0..<140 where sent.count < 1 { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(sent, ["book a table for two"])
    }

    /// #14811: words that a muted conversation holds go into the box when hands-free ends, and that box
    /// sends marked spoken. Drives `WakeDialogue.keepHeldWords` alone: the paused words never reach `reset`.
    func testHeldWordsLeftInTheBoxKeepTheirSpokenMarkOnSend() async throws {
        CountingTransport.reset()
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [CountingTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "held-words", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config)
        defer { session.close(); CountingTransport.reset() }
        let store = ChatStore(api: .init(session: session))
        let key = ThreadKey(assistant: "sample", thread: "one")
        store.messages[key] = []
        let model = DialogueState()
        @Bindable var bindings = model
        let mic = RecognitionFixture()
        let control = WakeDialogue(enabled: $bindings.enabled, muted: $bindings.muted,
            wakeOnly: $bindings.standby, acceptingMessage: $bindings.green, parkVoice: {},
            draft: Binding(get: { store.drafts[key, default: ""] }, set: { store.drafts[key] = $0 }),
            available: true, speaking: false, speech: nil,
            submit: { XCTFail("sent as voice: " + $0) }, report: { XCTFail($0) },
            microphone: mic, noteDictated: { store.draftBox.noteDictated(key) })
        let host = NSHostingView(rootView: control.environment(\.scenePhase, .active))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(10)) }
        try XCTUnwrap(mic.deliver)("Hey Trustee book a table", "Hey Trustee book a table", false, nil)
        model.muted = true // the words wait as paused ones
        for _ in 0..<100 where mic.deliver != nil { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(store.drafts[key, default: ""], "", "paused words wait outside the box")
        model.enabled = false
        for _ in 0..<100 where store.drafts[key, default: ""].isEmpty { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(store.drafts[key], "book a table")
        await store.send(key)
        XCTAssertEqual(CountingTransport.marks, ["spoken"], "held words that go typed skip Touch ID")
        window.contentView = nil
    }

    func testSingleWakeWordArmsTheFollowingTurn() async throws {
        let model = DialogueState()
        @Bindable var bindings = model
        let mic = RecognitionFixture()
        var sent: [String] = []
        let control = WakeDialogue(enabled: $bindings.enabled, muted: $bindings.muted,
            wakeOnly: $bindings.standby, acceptingMessage: $bindings.green, parkVoice: {},
            draft: $bindings.draft, available: true, speaking: false, speech: nil,
            submit: { sent.append($0); model.draft = "" }, report: { XCTFail($0) }, microphone: mic)
        let host = NSHostingView(rootView: control.environment(\.scenePhase, .inactive))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(20)) }
        let first = try XCTUnwrap(mic.deliver)
        // The recognition session starts in standby and survives activation.
        host.rootView = control.environment(\.scenePhase, .active)
        host.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(50))
        first("Hey Trustee first message", "Hey Trustee first message", false, nil)
        first("Hey Trustee", "Hey Trustee", true, nil)
        for _ in 0..<140 where sent.count < 1 { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(sent, ["first message"])
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(20)) }
        try XCTUnwrap(mic.deliver)("second message", nil, true, nil)
        for _ in 0..<140 where sent.count < 2 { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(sent, ["first message", "second message"])
    }

    /// Opt-in acoustic test. Route the Mac output to its speakers and use a second
    /// physical speaker as a reproducible near-end talker.
    func testAcousticSpeakerEchoAndInterruption() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let pcm = env["TRUSTY_TEST_MARIN_PCM"], let nearEnd = env["TRUSTY_TEST_SECOND_SPEAKER"] else {
            throw XCTSkip("Requires a Marin PCM fixture and an independent speaker.")
        }
        let audio = try Data(contentsOf: URL(fileURLWithPath: pcm))
        let text = env["TRUSTY_TEST_MARIN_TEXT"] ?? "Here’s what I found. The Mac build is ready. Would you like me to walk you through the changes?"
        let model = DialogueState()
        model.standby = true
        @Bindable var bindings = model
        let mic = DesktopDictation()
        let speech = ReplySpeech()
        var submitted: [String] = []
        var errors: [String] = []
        let composer = DesktopComposer(draft: $bindings.draft, pointSize: 16, action: .stop(true),
            accent: Foundry.accent, send: {}, stop: { speech.stop() }, report: { errors.append($0) },
            handsFree: $bindings.enabled, muted: $bindings.muted, wakeOnly: $bindings.standby,
            voiceAvailable: true, speech: speech, sendVoice: {
                submitted.append($0)
                speech.stop()
                model.draft = ""
            }, dialogueMicrophone: mic)
        let host = NSHostingView(rootView: composer.frame(width: 720).padding(6).frame(width: 732, height: 112).environment(\.scenePhase, .active))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 732, height: 112),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        defer { mic.cancel(); speech.stop(); window.contentView = nil }
        host.layoutSubtreeIfNeeded()
        for _ in 0..<160 where !mic.capturing && errors.isEmpty { try await Task.sleep(for: .milliseconds(50)) }
        guard mic.capturing else { return XCTFail("Microphone failed: "+errors.joined()) }
        func play(_ id: String) {
            speech.toggle(id, text: text) { _, receive in try await receive(audio) }
        }
        @discardableResult func speakNearby(_ phrase: String) throws -> Process {
            let talker = Process()
            talker.executableURL = URL(fileURLWithPath: "/usr/bin/say")
            talker.arguments = ["-a", nearEnd, "-r", "140", phrase]
            try talker.run()
            return talker
        }
        // Wait for actual input buffers after Core Audio switches the physical route.
        for _ in 0..<100 where mic.sample.captured == nil { try await Task.sleep(for: .milliseconds(30)) }
        XCTAssertNotNil(mic.sample.captured)
        try await Task.sleep(for: .milliseconds(350))
        try speakNearby("Hey Trusty")
        for _ in 0..<100 where model.standby { try await Task.sleep(for: .milliseconds(50)) }
        guard !model.standby else { return XCTFail("The composer did not enter active listening") }
        try await Task.sleep(for: .seconds(1))
        for trial in 1...2 {
            play("Marin alone round "+String(trial))
            XCTAssertFalse(mic.capturing)
            var leakedDrafts: [String] = []
            var silenceLeaked = false
            let checks = Int(Double(audio.count) / 48000 * 20) + 44
            for _ in 0..<checks {
                try await Task.sleep(for: .milliseconds(50))
                if !model.draft.isEmpty, leakedDrafts.last != model.draft { leakedDrafts.append(model.draft) }
                silenceLeaked = silenceLeaked || !model.draft.isEmpty || (speech.activeID != nil && mic.capturing)
            }
            XCTAssertFalse(silenceLeaked, "Echo paused playback or reached the composer: "+leakedDrafts.joined(separator: " / "))
            XCTAssertTrue(submitted.isEmpty)
            XCTAssertNil(speech.error)
            XCTAssertNil(speech.activeID)
            for _ in 0..<100 where !mic.capturing { try await Task.sleep(for: .milliseconds(50)) }
            XCTAssertTrue(mic.capturing, "Input should resume after the final buffer")
        }
        play("Marin interrupted")
        try await Task.sleep(for: .milliseconds(1100))
        XCTAssertFalse(mic.capturing)
        let shortVoice = try speakNearby("Yes")
        var briefPause = false
        for _ in 0..<160 {
            try await Task.sleep(for: .milliseconds(25))
            briefPause = briefPause || speech.paused
            if !shortVoice.isRunning && briefPause && !speech.paused { break }
        }
        XCTAssertTrue(briefPause, "A short voice should pause Marin")
        XCTAssertFalse(speech.paused)
        XCTAssertNotNil(speech.activeID)
        XCTAssertTrue(submitted.isEmpty)
        try speakNearby("Please change the meeting to tomorrow morning")
        for _ in 0..<180 where submitted.isEmpty {
            XCTAssertEqual(model.draft, "")
            try await Task.sleep(for: .milliseconds(50))
        }
        XCTAssertEqual(submitted.count, 1)
        XCTAssertEqual(submitted.first?.lowercased().filter { $0.isLetter }, "pleasechangethemeetingtotomorrowmorning")
        XCTAssertTrue(errors.isEmpty)
    }

    func testDictateButtonWritesPhysicalMicrophoneAudioIntoTheEditor() async throws {
        guard let device = ProcessInfo.processInfo.environment["TRUSTY_TEST_SECOND_SPEAKER"] else {
            throw XCTSkip("Requires an independent speaker near the microphone.")
        }
        let model = DialogueState()
        let microphone = DesktopDictation()
        model.enabled = false
        model.draft = "Typed draft"
        var sent: [String] = []
        let draft = Binding(get: { model.draft }, set: { model.draft = $0 })
        let composer = DesktopComposer(draft: draft, pointSize: 16, action: .send(true),
                                       accent: .orange, send: {}, stop: {}, sendVoice: { sent.append($0) }, dictation: microphone)
        let host = NSHostingView(rootView: composer.frame(width: 700))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 700, height: 100),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        defer { microphone.cancel(); window.contentView = nil }
        window.setFrameOrigin(NSPoint(x: -12000, y: -12000))
        window.orderBack(nil)
        defer { window.orderOut(nil) }
        try await Task.sleep(for: .milliseconds(250))
        let field = try XCTUnwrap(microphone.editor?.enclosingScrollView)
        let rect = field.convert(field.bounds, to: nil)
        // The dictation button immediately follows the native text field in the input row.
        let point = NSPoint(x: rect.maxX + 25, y: rect.midY)
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            let event = try XCTUnwrap(NSEvent.mouseEvent(with: type, location: point, modifierFlags: [],
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                context: nil, eventNumber: 1, clickCount: 1, pressure: 1))
            window.sendEvent(event)
        }
        for _ in 0..<200 where !microphone.capturing && microphone.issue == nil {
            try await Task.sleep(for: .milliseconds(50))
        }
        guard microphone.capturing else { return XCTFail(microphone.issue ?? "No microphone samples") }
        // Starting dictation and pausing before speaking must leave the field armed.
        try await Task.sleep(for: .seconds(12))
        XCTAssertTrue(microphone.capturing)
        let speaker = Process()
        speaker.executableURL = URL(fileURLWithPath: "/usr/bin/say")
        speaker.arguments = ["-a", device, "-r", "135", "Please update the draft"]
        try speaker.run()
        var peak: Float = 0
        for _ in 0..<200 where model.draft == "Typed draft" {
            peak = max(peak, microphone.sample.rms)
            try await Task.sleep(for: .milliseconds(50))
        }
        XCTAssertEqual(model.draft.lowercased().filter { $0.isLetter }, "typeddraftpleaseupdatethedraft", "Peak RMS: "+String(peak))
        XCTAssertTrue(sent.isEmpty)
        microphone.cancel()
    }

    func testFirstSpokenMessageAfterEnablingVoice() async throws {
        guard let device = ProcessInfo.processInfo.environment["TRUSTY_TEST_SECOND_SPEAKER"] else {
            throw XCTSkip("Requires an independent speaker near the microphone.")
        }
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 500, height: 50),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        let model = DialogueState()
        @Bindable var bindings = model
        model.draft = ""
        model.enabled = false
        let speech = ReplySpeech()
        let dialogue = DesktopDictation()
        var heard: [String] = []
        var issues: [String] = []
        let control = WakeDialogue(enabled: $bindings.enabled, muted: $bindings.muted,
            wakeOnly: $bindings.standby, acceptingMessage: $bindings.green, parkVoice: {},
            draft: $bindings.draft, available: true, speaking: false, speech: speech,
            submit: { heard.append($0) }, report: { issues.append($0) }, microphone: dialogue)
        let dialogueHost = NSHostingView(rootView: control.environment(\.scenePhase, .active))
        window.contentView = dialogueHost
        dialogueHost.layoutSubtreeIfNeeded()
        defer { dialogue.cancel() }
        func say(_ phrase: String) async throws {
            let voice = Process()
            voice.executableURL = URL(fileURLWithPath: "/usr/bin/say")
            voice.arguments = ["-a", device, "-r", "140", phrase]
            try voice.run()
            while voice.isRunning { try await Task.sleep(for: .milliseconds(25)) }
        }
        for joined in [true, false] {
            model.standby = true
            model.enabled = true
            for _ in 0..<180 where !dialogue.capturing && issues.isEmpty { try await Task.sleep(for: .milliseconds(50)) }
            guard dialogue.capturing else { return XCTFail(issues.joined()) }
            if joined { try await say("Hey Trustee, please update the draft") }
            else {
                try await say("Hey Trustee")
                try await Task.sleep(for: .milliseconds(500))
                try await say("Please update the draft")
            }
            for _ in 0..<180 where heard.isEmpty { try await Task.sleep(for: .milliseconds(50)) }
            XCTAssertEqual(heard.map { $0.lowercased().filter(\.isLetter) }, ["pleaseupdatethedraft"])
            XCTAssertEqual(model.draft, "")
            XCTAssertTrue(issues.isEmpty)
            model.enabled = false
            try await Task.sleep(for: .milliseconds(300))
            heard.removeAll()
        }
    }

    func testMuteKeepsStandbySilentUntilUnmuted() async throws {
        let model = DialogueState()
        model.muted = true
        @Bindable var bindings = model
        let fixture = RecognitionFixture()
        let composer = DesktopComposer(draft: $bindings.draft, pointSize: 16, action: .send(true),
            accent: .orange, send: {}, stop: {}, handsFree: $bindings.enabled, muted: $bindings.muted,
            wakeOnly: $bindings.standby, voiceAvailable: true, dialogueMicrophone: fixture)
        let host = NSHostingView(rootView: composer.frame(width: 720))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(500))
        XCTAssertNil(fixture.deliver)
        model.muted = false
        for _ in 0..<100 where fixture.deliver == nil { try await Task.sleep(for: .milliseconds(20)) }
        let lateResult = try XCTUnwrap(fixture.deliver)
        model.muted = true
        lateResult("Hey Trusty send this", "Hey Trusty send this", true, nil)
        XCTAssertEqual(model.draft, "")
        XCTAssertTrue(model.muted)
    }

    func testRecognizerCallbackWritesLiveWordsThroughMountedVoiceControls() async throws {
        try await checkComposer(audioFile: nil)
    }

    func testLocalSpeechAudioReachesMountedComposer() async throws {
        guard let path = ProcessInfo.processInfo.environment["TRUSTY_TEST_SPOKEN_DRAFT"] else {
            throw XCTSkip("Supply a recording of Hey Trustee followed by Please update the draft for the on-device speech check.")
        }
        try await checkComposer(audioFile: AVAudioFile(forReading: URL(fileURLWithPath: path)))
    }

    func testRawMultichannelMicrophoneCanUseSecondInput() async throws {
        guard let path = ProcessInfo.processInfo.environment["TRUSTY_TEST_SPOKEN_DRAFT"] else {
            throw XCTSkip("Requires a wake word and dictation recording.")
        }
        try await checkComposer(audioFile: AVAudioFile(forReading: URL(fileURLWithPath: path)), processed: false)
    }

    private func checkComposer(audioFile: AVAudioFile?, processed: Bool = true) async throws {
        let model = DialogueState()
        @Bindable var bindings = model
        var submitted: [String] = []
        let fixture = RecognitionFixture()
        fixture.file = audioFile
        fixture.processedInput = processed
        let composer = DesktopComposer(draft: $bindings.draft, pointSize: 16, action: .send(true),
            accent: .orange, send: {}, stop: {}, handsFree: $bindings.enabled, wakeOnly: $bindings.standby,
            voiceAvailable: true, sendVoice: { submitted.append($0) }, dialogueMicrophone: fixture)
        let host = NSHostingView(rootView: composer.frame(width: 720).environment(\.scenePhase, .active))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        func findField(_ view: NSView) -> DraftTextView? {
            if let field = view as? DraftTextView { return field }
            for child in view.subviews { if let field = findField(child) { return field } }
            return nil
        }
        let editor = try XCTUnwrap(findField(host))
        for _ in 0..<100 where fixture.deliver == nil { try await Task.sleep(for: .milliseconds(20)) }
        let deliver = try XCTUnwrap(fixture.deliver)
        if let file = audioFile {
            let feed = try XCTUnwrap(fixture.feed)
            let rate = file.processingFormat.sampleRate
            let format = try fourChannelFormat(rate: rate)
            let frames = AVAudioFrameCount(rate * 0.05)
            let source = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: frames))
            var sawWordsBeforeEnd = false
            while file.framePosition < file.length {
                try file.read(into: source, frameCount: frames)
                let block = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frames))
                block.frameLength = source.frameLength
                for channel in 0..<4 {
                    block.floatChannelData![channel].update(repeating: 0, count: Int(block.frameLength))
                }
                block.floatChannelData![processed ? 0 : 1].update(from: source.floatChannelData![0], count: Int(block.frameLength))
                feed(block, AVAudioTime(sampleTime: file.framePosition, atRate: rate))
                try await Task.sleep(for: .milliseconds(50))
                sawWordsBeforeEnd = sawWordsBeforeEnd || editor.string.lowercased().contains("please")
            }
            fixture.finishDialogueAudio()
            for _ in 0..<150 where submitted.isEmpty {
                try await Task.sleep(for: .milliseconds(30))
            }
            XCTAssertEqual(submitted.map { $0.lowercased().filter { $0.isLetter } }, ["pleaseupdatethedraft"])
            XCTAssertTrue(editor.string.isEmpty)
            XCTAssertFalse(sawWordsBeforeEnd)
            return
        }
        deliver("Hey Trustee", "Hey Trustee", true, nil)
        try await Task.sleep(for: .milliseconds(900))
        let restingHeight = host.fittingSize.height
        fixture.simulatedOnset = .now
        try await Task.sleep(for: .milliseconds(220))
        XCTAssertEqual(host.fittingSize.height, restingHeight, accuracy: 0.5, "Speech should not resize the composer")
        fixture.simulatedOnset = nil
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(host.fittingSize.height, restingHeight, accuracy: 0.5)
        for words in ["Please", "Please update", "Please update the draft"] {
            deliver(words, nil, false, nil)
            try await Task.sleep(for: .milliseconds(90))
            host.layoutSubtreeIfNeeded()
            XCTAssertTrue(model.draft.isEmpty)
            XCTAssertTrue(editor.string.isEmpty)
        }
        deliver("Please update the draft", nil, true, nil)
        try await Task.sleep(for: .milliseconds(800))
        XCTAssertTrue(submitted.isEmpty)
        deliver("before tomorrow", nil, true, nil)
        for _ in 0..<150 where submitted.isEmpty { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(submitted, ["Please update the draft before tomorrow"])
    }
}
