import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

/// #14631: a dictation with a speech model, from the fed samples to the box of the mounted composer.
@MainActor final class ModelDictationTests: XCTestCase {
    private let one = ThreadKey(assistant: "sample", thread: "one")
    private let two = ThreadKey(assistant: "sample", thread: "two")
    private var caches: OwnCaches!
    private var gate: SessionGate!
    private var store: ChatStore!
    private var model: FakeSpeechModel!
    private var window: NSWindow!
    private var made: [FedDictation] = []
    private var limits = DictationLimits()
    private var apple: [[Float]] = []
    private var appleAnswer: Result<String, ChatError> = .success("apple words")

    override func setUp() async throws {
        _ = NSApplication.shared
        CountingTransport.reset()
        model = FakeSpeechModel()
        caches = OwnCaches()
        gate = caches.gate()
        try unlock()
        store.drafts = [one: "Typed", two: "Other"]
    }

    override func tearDown() async throws {
        CountingTransport.reset()
        model.finishAll()
        window?.contentView = nil
        window?.orderOut(nil)
        gate.lock()
        await caches.remove()
    }

    private func unlock() throws {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [CountingTransport.self]
        gate.start(NativeSession(port: 1, signer: .init(), challenge: "dictation", process: Process(),
                                 input: Pipe().fileHandleForWriting, configuration: config), owner: "sample-key")
        store = try caches.store(of: gate)
        store.messages = [one: [], two: []]
        store.selection = one
    }

    private func mount() async throws {
        let view = DictationThreads(gate: gate) { [self] in
            let mic = FedDictation(model: model)
            mic.limits = limits
            mic.appleWords = { [weak self] samples in
                guard let self else { throw CancellationError() }
                apple.append(samples)
                return try appleAnswer.get()
            }
            made.append(mic)
            return mic
        }
        window = NSWindow(contentRect: NSRect(x: -12000, y: -12000, width: 700, height: 100),
                          styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = NSHostingView(rootView: view)
        window.orderBack(nil)
        try await settle()
    }

    private func settle() async throws {
        window.contentView?.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(150))
    }

    private func until(_ what: String, line: UInt = #line, _ ready: () -> Bool) async throws {
        for _ in 0..<400 where !ready() { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertTrue(ready(), what, line: line)
    }

    private func editor() throws -> DraftTextView {
        func find(_ view: NSView) -> DraftTextView? {
            (view as? DraftTextView) ?? view.subviews.lazy.compactMap(find).first
        }
        return try XCTUnwrap(find(try XCTUnwrap(window.contentView)))
    }

    /// The dictation of the composer on screen.
    private func shownMic() throws -> FedDictation {
        let shown = try editor()
        return try XCTUnwrap(made.last { $0.editor === shown })
    }

    private func pressMicrophone() throws {
        let field = try XCTUnwrap(editor().enclosingScrollView)
        let rect = field.convert(field.bounds, to: nil)
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            window.sendEvent(try XCTUnwrap(NSEvent.mouseEvent(with: type, location: NSPoint(x: rect.maxX + 25, y: rect.midY),
                modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                context: nil, eventNumber: 1, clickCount: 1, pressure: 1)))
        }
    }

    private func pressReturn() throws {
        try editor().keyDown(with: try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
            windowNumber: window.windowNumber, context: nil, characters: "\r", charactersIgnoringModifiers: "\r",
            isARepeat: false, keyCode: 36)))
    }

    /// Presses the microphone, speaks and leaves the recording open.
    private func record() async throws -> FedDictation {
        try pressMicrophone()
        let mic = try shownMic()
        XCTAssertTrue(mic.speechEngine.usesModel)
        XCTAssertEqual(mic.caption?.hasSuffix("Dictating with Sample model."), true)
        try mic.hearVoice()
        return mic
    }

    /// Ends in a recognition that the model holds.
    private func recognize() async throws -> FedDictation {
        model.answer = nil
        try await mount()
        let mic = try await record()
        try pressMicrophone()
        try await until("the model has the recording") { model.heard.count == 1 }
        XCTAssertTrue(mic.recognizing)
        return mic
    }

    private func sent(_ key: ThreadKey) -> [String] { store.messages[key, default: []].filter(\.fromUser).map(\.text) }

    func testEverySampleFromTheFirstBufferReachesTheModelAndTheTextFillsTheBox() async throws {
        try await mount()
        try pressMicrophone()
        let mic = try shownMic()
        let spoken = (0..<4800).map { Float($0 % 97) / 200 }
        for start in stride(from: 0, to: spoken.count, by: 480) { try mic.hear(Array(spoken[start..<start + 480])) }
        try pressMicrophone()
        try await until("the words are in the box") { store.drafts[one] == "Typed spoken words" }
        XCTAssertEqual(model.heard, [spoken])
        XCTAssertFalse(mic.active)
        XCTAssertNil(mic.caption)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(CountingTransport.turns, 0, "dictation never sends")
    }

    func testAChangeOfTheCaptureRouteKeepsTheFirstSamples() throws {
        let mic = FedDictation(model: model)
        mic.toggle { _ in }
        let first = tone(seconds: 0.1, rate: 16_000), second = first.map { -$0 }
        try mic.hear(first)
        try mic.openInput()
        try mic.hear(second)
        mic.finishManualInput()
        let words = expectation(description: "recognized")
        mic.finish { words.fulfill() }
        wait(for: [words], timeout: 3)
        XCTAssertEqual(model.heard, [first + second])
    }

    func testASlowRecognitionShowsAndKeepsWhatIsTypedMeanwhile() async throws {
        let mic = try await recognize()
        XCTAssertEqual(mic.caption, "Recognizing…")
        XCTAssertFalse(mic.capturing)
        // Longer than the 1.2 s that Apple's last result gets.
        try await Task.sleep(for: .milliseconds(1400))
        XCTAssertTrue(mic.recognizing)
        let box = try editor()
        box.setSelectedRange(NSRange(location: 5, length: 0))
        box.insertText(" more", replacementRange: box.selectedRange())
        model.finish("spoken words")
        try await until("both texts are in the box") { store.drafts[one] == "Typed more spoken words" }
        try await until("the composer is free again") { !mic.active && mic.caption == nil }
        XCTAssertEqual(CountingTransport.turns, 0)
    }

    func testUnfinishedInputMethodTextAndTheWordsAreBothKept() async throws {
        _ = try await recognize()
        let box = try editor()
        box.setSelectedRange(NSRange(location: 5, length: 0))
        box.setMarkedText(" ka", selectedRange: NSRange(location: 3, length: 0), replacementRange: NSRange(location: 5, length: 0))
        XCTAssertTrue(box.hasMarkedText())
        model.finish("spoken words")
        try await until("both texts are in the box") { store.drafts[one] == "Typed ka spoken words" }
        try await settle()
        XCTAssertFalse(box.hasMarkedText())
        XCTAssertEqual(box.string, "Typed ka spoken words", "a later key press writes the box back from here")
    }

    func testTheWordsGoToTheirOwnConversationAfterAChange() async throws {
        _ = try await recognize()
        store.selection = two
        try await settle()
        model.finish("spoken words")
        try await until("the first box has them") { store.drafts[one] == "Typed spoken words" }
        XCTAssertEqual(store.drafts[two], "Other")
        XCTAssertEqual(CountingTransport.turns, 0)
    }

    func testAClosedViewEndsTheRecordingAndItsWordsAreKept() async throws {
        try await mount()
        _ = try await record()
        window.contentView = nil
        try await until("the box has them") { store.drafts[one] == "Typed spoken words" }
        XCTAssertEqual(CountingTransport.turns, 0)
    }

    func testComingBackShowsTheRunningRecognitionAndSendWaitsForIt() async throws {
        let mic = try await recognize()
        store.selection = two
        try await settle()
        store.selection = one
        try await settle()
        XCTAssertTrue(try shownMic() === mic, "the same dictation is on screen again")
        XCTAssertEqual(mic.caption, "Recognizing…")
        try pressReturn()
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(CountingTransport.turns, 0, "the message waits")
        model.finish("spoken words")
        try await until("one message with the words") { sent(one) == ["Typed spoken words"] }
    }

    func testANewDictationWhileTheFirstIsRecognizedKeepsBothInOrder() async throws {
        let mic = try await recognize()
        try pressMicrophone()
        XCTAssertFalse(mic.recognizing, "a new recording runs")
        XCTAssertTrue(mic.active)
        try mic.hearVoice()
        model.answer = .success("second words")
        try pressMicrophone()
        try await until("the model has both") { model.heard.count == 2 }
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(store.drafts[one], "Typed", "the second words wait for the first")
        model.finish("first words")
        try await until("both are there") { store.drafts[one] == "Typed first words second words" }
        XCTAssertEqual(CountingTransport.turns, 0)
    }

    func testReturnSendsTheMessageWithItsLastWordsOnce() async throws {
        model.answer = nil
        try await mount()
        _ = try await record()
        try pressReturn()
        try pressReturn()
        try await until("the model has the recording") { model.heard.count == 1 }
        XCTAssertEqual(CountingTransport.turns, 0)
        model.finish("spoken words")
        try await until("sent with the words") { sent(one) == ["Typed spoken words"] }
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(CountingTransport.turns, 1)
        XCTAssertEqual(store.drafts[one], "")
    }

    /// Return for the first recording, then a second one whose words are ready first. The Mac holds the message.
    private func sendTheFirstAndKeepTheSecond() async throws {
        CountingTransport.held = "/chat/turn"
        let mic = try await recognize()
        try pressReturn()
        try pressMicrophone()
        try mic.hearVoice()
        model.answer = .success("second words")
        try pressMicrophone()
        try await until("the model has both") { model.heard.count == 2 }
        model.finish("first words")
        try await until("the message is on its way, and the second words are in the box") {
            CountingTransport.turns == 1 && store.drafts[one] == "Typed first words second words"
        }
    }

    func testWordsAfterReturnStayInTheBoxAndTheSentOnesLeaveIt() async throws {
        try await sendTheFirstAndKeepTheSecond()
        CountingTransport.held = nil
        try await until("one message went out") { sent(one) == ["Typed first words"] }
        XCTAssertEqual(store.drafts[one], "second words")
        try await until("the reply has ended") { !store.busy.contains(one) }
        try await settle()
        XCTAssertEqual(try editor().string, "second words")
        XCTAssertEqual(CountingTransport.turns, 1)
        try pressReturn()
        try await until("the next message has only the new words") { sent(one) == ["Typed first words", "second words"] }
        XCTAssertEqual(store.drafts[one], "")
    }

    func testARefusedMessageStaysInTheBoxOnceWithTheWordsAfterIt() async throws {
        CountingTransport.refusesTurns = true
        try await sendTheFirstAndKeepTheSecond()
        CountingTransport.held = nil
        try await until("it is refused") { store.errors[one] != nil && !store.busy.contains(one) }
        XCTAssertEqual(sent(one), [])
        XCTAssertEqual(store.drafts[one], "Typed first words second words")
        CountingTransport.refusesTurns = false
        try await settle()
        try pressReturn()
        try await until("everything goes out once") { sent(one) == ["Typed first words second words"] }
        XCTAssertEqual(store.drafts[one], "")
    }

    func testOnlyWhatCameAfterTheMessageStaysInTheBox() async throws {
        let changes: [(String, (ChatStore, ThreadKey) -> Void, String)] = [
            ("nothing", { _, _ in }, ""),
            ("dictated", { $0.draftBox.append("more words", to: $1) }, "more words"),
            ("typed", { $0.drafts[$1] = "Typed\nmore" }, "more"),
            ("changed inside", { $0.drafts[$1] = "Typing" }, "Typing"),
            ("emptied and typed again", { $0.drafts[$1] = ""; $0.drafts[$1] = "Typed again" }, "Typed again"),
        ]
        for (name, change, rest) in changes {
            // A slow file: the text was taken before its upload.
            CountingTransport.held = "/chat/attach/"
            store.messages[one] = []
            store.drafts[one] = "Typed"
            store.addAttachments([DraftAttachment(name: "notes.txt", data: Data(count: CountingTransport.fileBytes))], to: one)
            let sending = Task { await store.send(one) }
            try await until(name + ": the file is on its way") { store.draftBox.sending[one] == "Typed" }
            change(store, one)
            CountingTransport.held = nil
            await sending.value
            XCTAssertEqual(sent(one), ["Typed"], name)
            XCTAssertEqual(store.drafts[one], rest, name)
            XCTAssertEqual(store.attachments[one]?.count, 0, name)
        }
        XCTAssertEqual(CountingTransport.turns, changes.count)
    }

    /// The iPhone app seals the unsent text while a shortcut runs; iOS may end the app before it is back.
    func testAReceiptNeverDeletesTheSealedCopyOfLaterWords() {
        for (sealed, rest) in [(one, "Typed more"), (two, "more")] {
            let box = DraftBox()
            box.drafts = [one: "Typed", two: "Other"]
            box.sends("Typed", of: one)
            box.drafts[one] = "Typed more"
            box.kept = (sealed, box.drafts[sealed, default: ""], {})
            box.accepted("Typed", of: one)
            XCTAssertEqual(box.kept?.key, sealed, "the copy stays")
            XCTAssertEqual(box.drafts[one], rest)
        }
    }

    func testAWaitThatEndsAsTheWordsSettleLeavesNoNote() async throws {
        let queue = DictationQueue()
        var messages = 0
        queue.open()
        queue.send(within: .milliseconds(500)) { messages += 1 }
        try await Task.sleep(for: .milliseconds(20)) // The wait has begun.
        func holdTheMainThread() { usleep(700_000) } // It ends, and cannot say so yet.
        holdTheMainThread()
        queue.close("words", deliver: { _ in })
        XCTAssertEqual(messages, 1)
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertFalse(queue.late)
    }

    func testAfterItsLimitTheMessageIsHeldBackWithAReason() async throws {
        limits.sending = .milliseconds(80)
        let mic = try await recognize()
        try pressReturn()
        try await until("the reason shows") { mic.caption == DictationLimits.sendingNote }
        XCTAssertTrue(mic.recognizing)
        model.finish("spoken words")
        try await until("the words still come") { store.drafts[one] == "Typed spoken words" }
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(CountingTransport.turns, 0, "never sent without a new press")
        try pressReturn()
        try await until("sent on the second press") { sent(one) == ["Typed spoken words"] }
    }

    func testAFailedModelIsReplacedByAppleOnTheSameSamples() async throws {
        model.answer = .failure(ChatError("Made-up failure."))
        try await mount()
        let mic = try await record()
        try pressMicrophone()
        try await until("Apple's words are in the box") { store.drafts[one] == "Typed apple words" }
        XCTAssertEqual(apple, model.heard)
        XCTAssertEqual(mic.caption, "Sample model failed, so Apple speech recognition wrote this text. Please check it.")
    }

    func testWhenBothFailTheUserIsToldAndAWaitingMessageStays() async throws {
        model.answer = .failure(ChatError("Made-up failure."))
        appleAnswer = .failure(ChatError("Made-up failure."))
        try await mount()
        let mic = try await record()
        try pressReturn()
        try await until("the failure shows") {
            mic.caption?.hasPrefix("Dictation failed") == true && mic.caption?.hasSuffix("The message was not sent.") == true
        }
        XCTAssertFalse(mic.active)
        XCTAssertEqual(store.drafts[one], "Typed")
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(CountingTransport.turns, 0)
    }

    func testAFailedEarlierRecordingHoldsTheMessageBackAndIsNamed() async throws {
        appleAnswer = .failure(ChatError("Made-up failure."))
        let mic = try await recognize()
        try pressMicrophone()
        try mic.hearVoice()
        model.answer = .success("second words")
        try pressReturn()
        try await until("the model has both") { model.heard.count == 2 }
        model.fail()
        try await until("the second words are in the box") { store.drafts[one] == "Typed second words" }
        XCTAssertEqual(mic.caption?.hasPrefix("Dictation failed"), true)
        XCTAssertEqual(mic.caption?.hasSuffix(DictationQueue.heldNote), true)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(CountingTransport.turns, 0)
        try pressReturn()
        try await until("sent on the next press") { sent(one) == ["Typed second words"] }
        XCTAssertNil(mic.caption)
    }

    func testTheNoteOfAnEarlierRecordingStaysAfterTheNextOne() async throws {
        let mic = try await recognize()
        try pressMicrophone()
        try mic.hearVoice()
        model.answer = .success("second words")
        model.fail()
        try await until("Apple stood in for the first") { store.drafts[one] == "Typed apple words" }
        try pressMicrophone()
        try await until("both are there") { store.drafts[one] == "Typed apple words second words" }
        XCTAssertEqual(mic.caption, "Sample model failed, so Apple speech recognition wrote this text. Please check it.")
    }

    func testABrokenMicrophoneLeavesTheEarlierRecordingInCharge() async throws {
        let mic = try await recognize()
        mic.brokenMicrophone = true
        try pressMicrophone()
        XCTAssertTrue(mic.recognizing)
        XCTAssertEqual(mic.caption, "No microphone. Recognizing…")
        store.selection = two
        try await settle()
        store.selection = one
        try await settle()
        XCTAssertTrue(try shownMic() === mic, "the running dictation was kept")
        try pressReturn()
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(CountingTransport.turns, 0, "the message waits")
        model.finish("first words")
        try await until("sent with the words") { sent(one) == ["Typed first words"] }
    }

    func testAppleWordsWaitForAnEarlierRecordingOfTheModel() async throws {
        let mic = try await recognize()
        model.state = .preparing
        try pressMicrophone()
        XCTAssertFalse(mic.speechEngine.usesModel)
        mic.receiveManual("second words", final: false)
        try pressReturn()
        mic.receiveManual("second words", final: true)
        XCTAssertTrue(mic.recognizing)
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(store.drafts[one], "Typed")
        XCTAssertEqual(CountingTransport.turns, 0)
        model.finish("first words")
        try await until("one message, in order") { sent(one) == ["Typed first words second words"] }
        XCTAssertEqual(CountingTransport.turns, 1)
    }

    func testARunningDictationBlocksARelaunch() async throws {
        store.drafts = [:]
        model.answer = nil
        try await mount()
        XCTAssertNil(gate.unsentWork)
        _ = try await record()
        let reason = "Finish your dictation before relaunching."
        XCTAssertEqual(gate.unsentWork, reason, "it records")
        store.selection = two
        try await until("the model has the recording") { model.heard.count == 1 }
        XCTAssertEqual(gate.unsentWork, reason, "in another conversation")
        gate.lock()
        try await settle()
        XCTAssertEqual(gate.unsentWork, reason, "behind the lock")
        model.finish("spoken words")
        try await until("now the draft blocks it") { gate.unsentWork == "Send or clear your drafts before relaunching." }
    }

    func testALockKeepsTheRecognitionAndSendWaitsForItAfterwards() async throws {
        let mic = try await recognize()
        gate.lock()
        try await settle()
        try unlock()
        try await settle()
        XCTAssertTrue(try shownMic() === mic, "the running dictation is on screen again")
        try pressReturn()
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(CountingTransport.turns, 0, "the message waits")
        model.finish("spoken words")
        try await until("sent on the new session") { sent(one) == ["Typed spoken words"] }
        XCTAssertEqual(CountingTransport.turns, 1)
    }

    func testAModelThatNeverAnswersIsGivenUp() async throws {
        limits.recognition = .milliseconds(400)
        let mic = try await recognize()
        try await until("Apple stands in") { store.drafts[one] == "Typed apple words" }
        model.finish("late words")
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(store.drafts[one], "Typed apple words", "the late answer adds nothing")
        XCTAssertFalse(mic.active)
    }

    func testTheLongestRecordingEndsWithAReasonAndKeepsItsWords() async throws {
        limits.recording = .seconds(1)
        try await mount()
        try pressMicrophone()
        let mic = try shownMic()
        try mic.hear(tone(seconds: 1.5, rate: 16_000))
        try await until("the words are in the box") { store.drafts[one] == "Typed spoken words" }
        XCTAssertEqual(model.heard.map(\.count), [16_000])
        XCTAssertEqual(mic.caption, limits.recordingNote)
    }

    func testAPauseAfterAVoiceEndsTheRecording() async throws {
        try await mount()
        let mic = try await record()
        for _ in 0..<8 {
            try await Task.sleep(for: .milliseconds(60))
            try mic.hearVoice()
        }
        XCTAssertTrue(mic.active)
        XCTAssertFalse(mic.recognizing)
        try await until("the pause ends it") { store.drafts[one] == "Typed spoken words" }
    }

    func testAModelThatIsNotReadyLeavesTheDictationToAppleAndSaysWhy() async throws {
        model.state = .released
        try await mount()
        XCTAssertEqual(model.calls, ["prepare"], "a model on this Mac is loaded; nothing is downloaded")
        model.state = .notDownloaded
        try pressMicrophone()
        let mic = try shownMic()
        XCTAssertEqual(mic.speechEngine, .apple(reason: "Sample model is not downloaded yet. You can download it in Settings."))
        XCTAssertEqual(mic.caption, "Using Apple speech recognition. Sample model is not downloaded yet. You can download it in Settings.")
        model.state = .ready
        XCTAssertFalse(mic.speechEngine.usesModel, "the engine stays for this dictation")
        mic.receiveManual("two words", final: false)
        mic.finishManualInput()
        mic.receiveManual("two words", final: true)
        XCTAssertEqual(store.drafts[one], "Typed two words")
        XCTAssertTrue(mic.speechEngine.usesModel, "the next one is chosen anew")
        XCTAssertEqual(model.calls, ["prepare"])
        XCTAssertTrue(model.heard.isEmpty)
    }
}
