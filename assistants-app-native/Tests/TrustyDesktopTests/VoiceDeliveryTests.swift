import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

/// Starts without permission prompts or a microphone; the words come from the test.
@MainActor private final class SilentDictation: DesktopDictation {
    override func toggle(keep: @escaping (String) -> Void) {
        if active { finishManualInput() } else { beginMessage(keep: keep) }
    }

    var deliver: (@MainActor (String?, String?, Bool, String?) -> Void)?
    override func listenForDialogue(_ update: @escaping @MainActor (String?, String?, Bool, String?) -> Void) async throws {
        deliver = update
    }
}

@MainActor @Observable private final class VoiceBox {
    var text = "Typed"
    var enabled = true
    var muted = false
    var standby = true
    var green = false
}

/// Shows one thread's composer while the gate is open, as `SessionView` does.
private struct GatedComposer: View {
    let gate: SessionGate
    let key: ThreadKey
    let mic: DesktopDictation
    var body: some View {
        if let store = gate.store {
            DesktopComposer(draft: Binding(get: { store.drafts[key, default: ""] }, set: { store.drafts[key] = $0 }),
                            pointSize: 16, action: .send(true), accent: .orange, send: { XCTFail("sent") }, stop: {},
                            dictation: mic).frame(width: 700)
        } else {
            Text("Locked")
        }
    }
}

/// Shows the selected thread's composer wired to the real store, as `DesktopView` does.
private struct ThreadComposer: View {
    let gate: SessionGate
    let mic: DesktopDictation
    var body: some View {
        if let store = gate.store, let key = store.selection {
            DesktopComposer(draft: Binding(get: { store.drafts[key, default: ""] }, set: { store.drafts[key] = $0 }),
                            pointSize: 16,
                            action: ComposerAction(phase: store.phase[key], stopping: false, canSend: !store.drafts[key, default: ""].isEmpty),
                            accent: .orange, send: { Task { await store.send(key) } }, stop: {},
                            dictation: mic).id(key).frame(width: 700)
        } else {
            Text("Locked")
        }
    }
}

private final class TurnTransport: URLProtocol, @unchecked Sendable {
    nonisolated(unsafe) static var turnStatus = 200
    nonisolated(unsafe) static var turns = 0
    nonisolated(unsafe) static var histories = 0
    /// Keeps the reply stream open after its first words.
    nonisolated(unsafe) static var holdStream = false
    nonisolated(unsafe) static var streamHeld = false
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let path = request.url!.path
        var code = 404, type = "application/json", text = "{}"
        if path.hasSuffix("/chat/turn") {
            Self.turns += 1
            code = Self.turnStatus
            text = code == 200 ? #"{"turn_id":"v","thread":{"id":"t","assistant":"izzie","name":"Test","project":"Inbox"}}"#
                : #"{"error":"unavailable"}"#
        } else if path.hasSuffix("/stream/v") {
            code = 200
            type = "text/event-stream"
            text = "event: chunk\ndata: {\"text\":\"Hello\"}\n\nevent: done\ndata: {}\n\n"
        } else if path.hasSuffix("/chat/cancel/v") {
            code = 200
            text = #"{"turn_id":"v","state":"cancelling"}"#
        } else if path.hasSuffix("/threads/t") {
            Self.histories += 1
        }
        let held = Self.holdStream && type == "text/event-stream"
        if held { text = "event: chunk\ndata: {\"text\":\"Hello\"}\n\n" }
        let response = HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: "HTTP/1.1",
                                       headerFields: ["Content-Type": type])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        if held { Self.streamHeld = true } else { client?.urlProtocolDidFinishLoading(self) }
    }
    override func stopLoading() {}
}

@MainActor final class VoiceDeliveryTests: XCTestCase {
    private var caches: OwnCaches!

    override func setUp() async throws { caches = OwnCaches() }
    override func tearDown() async throws { await caches.remove() }

    /// Drives the mounted composer's own microphone button.
    func testDictationFillsTheBoxAndNeverSendsHoweverItEnds() async throws {
        let endings: [(String, (SilentDictation, NSWindow) -> Void)] = [
            ("button", { mic, window in self.pressMicrophone(mic, in: window) }),
            ("silence", { _, _ in }),
            ("recognizer final", { mic, _ in mic.finishManualInput(); mic.receiveManual("two words", final: true) }),
            ("view closed", { _, window in window.contentView = nil })
        ]
        for (name, end) in endings {
            let box = VoiceBox()
            let mic = SilentDictation()
            let composer = DesktopComposer(draft: Binding(get: { box.text }, set: { box.text = $0 }), pointSize: 16,
                action: .send(true), accent: .orange, send: { XCTFail(name + " pressed Send") }, stop: {},
                sendVoice: { XCTFail(name + " sent " + $0) }, dictation: mic)
            let host = NSHostingView(rootView: composer.frame(width: 700))
            let window = NSWindow(contentRect: NSRect(x: -12000, y: -12000, width: 700, height: 100),
                                  styleMask: [.borderless], backing: .buffered, defer: false)
            window.contentView = host
            window.orderBack(nil)
            defer { window.orderOut(nil) }
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(150))
            pressMicrophone(mic, in: window)
            XCTAssertTrue(mic.active, name)
            mic.receiveManual("two words", final: false)
            end(mic, window)
            for _ in 0..<150 where mic.active { try await Task.sleep(for: .milliseconds(20)) }
            XCTAssertFalse(mic.active, name)
            XCTAssertEqual(box.text, "Typed two words", name)
        }
    }

    /// #14218: the Mac says "starting" until sound arrives, and a last result after 0.9 s still counts.
    func testALateLastResultIsKeptAndTheStartShows() async throws {
        let mic = SilentDictation()
        var kept: [String] = []
        XCTAssertFalse(mic.starting)
        mic.beginMessage { kept.append($0) }
        XCTAssertTrue(mic.starting, "no sound yet")
        mic.receiveManual("call the", final: false)
        mic.finishManualInput()
        XCTAssertFalse(mic.starting)
        try await Task.sleep(for: .milliseconds(900))
        mic.receiveManual("call the garage", final: true)
        XCTAssertEqual(kept, ["call the garage"])
        XCTAssertFalse(mic.active)
    }

    /// Leaving the conversation mid-utterance fills the box and sends nothing, whichever way it ends.
    func testLeavingInteractiveModeMidUtteranceKeepsTheWordsUnsent() async throws {
        let ways: [(String, (VoiceBox) -> Void)] = [
            ("turned off", { $0.enabled = false }),
            ("turned off while paused", { $0.muted = true; $0.enabled = false })
        ]
        for (name, leave) in ways {
            let model = VoiceBox()
            @Bindable var bindings = model
            let mic = SilentDictation()
            let control = WakeDialogue(enabled: $bindings.enabled, muted: $bindings.muted,
                wakeOnly: $bindings.standby, acceptingMessage: $bindings.green, parkVoice: {},
                draft: $bindings.text, available: true, speaking: false, speech: nil,
                submit: { XCTFail(name + " sent " + $0) }, report: { XCTFail($0) }, microphone: mic)
            let host = NSHostingView(rootView: control.environment(\.scenePhase, .active))
            let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
                styleMask: [.borderless], backing: .buffered, defer: false)
            window.contentView = host
            host.layoutSubtreeIfNeeded()
            for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(10)) }
            try XCTUnwrap(mic.deliver)("Hey Trusty book a table", "Hey Trusty book a table", false, nil)
            leave(model)
            // Longer than the pause that ends a turn.
            try await Task.sleep(for: .milliseconds(2200))
            XCTAssertEqual(model.text, "Typed book a table", name)
        }
    }

    func testWordsHeardBeforeAReplyPlaysGoInTheBoxAndItsEchoDoesNot() async throws {
        let model = VoiceBox()
        @Bindable var bindings = model
        let mic = SilentDictation()
        let speech = ReplySpeech()
        let control = WakeDialogue(enabled: $bindings.enabled, muted: $bindings.muted,
            wakeOnly: $bindings.standby, acceptingMessage: $bindings.green, parkVoice: {},
            draft: $bindings.text, available: true, speaking: false, speech: speech,
            submit: { XCTFail("sent " + $0) }, report: { XCTFail($0) }, microphone: mic)
        let host = NSHostingView(rootView: control.environment(\.scenePhase, .active))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(10)) }
        let heard = try XCTUnwrap(mic.deliver)
        heard("Hey Trusty book a table", "Hey Trusty book a table", false, nil)
        speech.toggle("r", text: "The train leaves at six") { _, _ in try await Task.sleep(for: .seconds(10)) }
        heard("the train leaves at six", nil, true, nil)
        for _ in 0..<100 where model.text == "Typed" { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(speech.activeID, "r")
        XCTAssertEqual(model.text, "Typed book a table")
        speech.stop()
        heard("leaves at six", nil, true, nil)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(model.text, "Typed book a table")
    }

    func testLockKeepsUnsentWordsAndFilesForTheSameEnrollmentOnly() async throws {
        func fixtureSession() -> NativeSession {
            let configuration = URLSessionConfiguration.ephemeral
            configuration.protocolClasses = [TurnTransport.self]
            return NativeSession(port: 1, signer: .init(), challenge: "lock", process: Process(),
                                 input: Pipe().fileHandleForWriting, configuration: configuration)
        }
        let one = ThreadKey(assistant: "sample", thread: "one")
        let two = ThreadKey(assistant: "sample", thread: "two")
        let gate = caches.gate()
        defer { gate.lock() }
        gate.start(fixtureSession(), owner: "sample-key")
        let first = try caches.store(of: gate)
        first.drafts = [one: "Typed", two: "Other words"]
        first.attachments[two] = [DraftAttachment(name: "notes.txt", data: Data([1]))]
        let mic = SilentDictation()
        let host = NSHostingView(rootView: GatedComposer(gate: gate, key: one, mic: mic))
        let window = NSWindow(contentRect: NSRect(x: -12000, y: -12000, width: 700, height: 100),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        window.orderBack(nil)
        defer { window.orderOut(nil) }
        host.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(150))
        pressMicrophone(mic, in: window)
        XCTAssertTrue(mic.active)
        mic.receiveManual("two words", final: false)

        gate.lock()
        XCTAssertNil(gate.store)
        for _ in 0..<150 where mic.active { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertFalse(mic.active, "the lock ends dictation")

        gate.start(fixtureSession(), owner: "sample-key")
        let second = try caches.store(of: gate)
        XCTAssertFalse(second === first)
        XCTAssertEqual(second.drafts, [one: "Typed two words", two: "Other words"])
        XCTAssertEqual(second.attachments[two]?.map(\.name), ["notes.txt"])

        for owner in ["other-key", nil] as [String?] {
            gate.lock()
            gate.start(fixtureSession(), owner: owner)
            let other = try caches.store(of: gate)
            XCTAssertEqual(other.drafts, [:])
            XCTAssertEqual(other.attachments.count, 0)
        }
    }

    private let one = ThreadKey(assistant: "izzie", thread: "t")
    private let two = ThreadKey(assistant: "izzie", thread: "two")

    /// Dictates "two" after "Typed", presses Return and runs `then` during the wait for the last result.
    private func pressReturnWhileDictating(_ then: (SilentDictation, SessionGate) throws -> Void) async throws -> ChatStore {
        func session() -> NativeSession {
            let configuration = URLSessionConfiguration.ephemeral
            configuration.protocolClasses = [TurnTransport.self]
            return NativeSession(port: 1, signer: .init(), challenge: "return", process: Process(),
                                 input: Pipe().fileHandleForWriting, configuration: configuration)
        }
        TurnTransport.turns = 0
        TurnTransport.turnStatus = 200
        let gate = caches.gate()
        defer { gate.lock() }
        gate.start(session(), owner: "sample-key")
        let store = try caches.store(of: gate)
        store.messages = [one: [], two: []]
        store.drafts[one] = "Typed"
        store.selection = one
        let mic = SilentDictation()
        let host = NSHostingView(rootView: ThreadComposer(gate: gate, mic: mic))
        let window = NSWindow(contentRect: NSRect(x: -12000, y: -12000, width: 700, height: 100),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        window.orderBack(nil)
        defer { window.orderOut(nil) }
        host.layoutSubtreeIfNeeded()
        try await Task.sleep(for: .milliseconds(150))
        pressMicrophone(mic, in: window)
        XCTAssertTrue(mic.active)
        mic.receiveManual("two", final: false)
        try pressReturn(mic)
        try then(mic, gate)
        for _ in 0..<150 where mic.active { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertFalse(mic.active, "the wait has a limit")
        // Long enough for a second message to show.
        try await Task.sleep(for: .milliseconds(800))
        return store
    }

    private func pressReturn(_ mic: DesktopDictation) throws {
        let editor = try XCTUnwrap(mic.editor)
        editor.keyDown(with: try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
            windowNumber: editor.window?.windowNumber ?? 0, context: nil, characters: "\r", charactersIgnoringModifiers: "\r",
            isARepeat: false, keyCode: 36)))
    }

    func testReturnDuringDictationSendsTheLastWords() async throws {
        for (last, sent) in [("two words", "Typed two words"), (nil, "Typed two")] as [(String?, String)] {
            let store = try await pressReturnWhileDictating { mic, _ in
                if let last { mic.receiveManual(last, final: true) }
            }
            XCTAssertEqual(store.messages[one]?.filter(\.fromUser).map(\.text), [sent])
            XCTAssertEqual(TurnTransport.turns, 1)
            XCTAssertEqual(store.drafts[one], "")
        }
    }

    func testASecondReturnDuringTheWaitSendsNothingExtra() async throws {
        let store = try await pressReturnWhileDictating { mic, _ in
            try pressReturn(mic)
            mic.receiveManual("two words", final: true)
        }
        XCTAssertEqual(store.messages[one]?.filter(\.fromUser).map(\.text), ["Typed two words"])
        XCTAssertEqual(TurnTransport.turns, 1)
    }

    func testAThreadChangeDuringTheWaitSendsToTheOldThreadOnly() async throws {
        let store = try await pressReturnWhileDictating { _, gate in gate.store?.selection = two }
        XCTAssertEqual(store.messages[one]?.filter(\.fromUser).map(\.text), ["Typed two"])
        XCTAssertEqual(store.messages[two]?.count, 0)
        XCTAssertEqual(store.drafts[two, default: ""], "")
        XCTAssertEqual(TurnTransport.turns, 1)
    }

    func testALockOrAnEmptiedBoxDuringTheWaitSendsNothing() async throws {
        let locked = try await pressReturnWhileDictating { _, gate in gate.lock() }
        XCTAssertEqual(TurnTransport.turns, 0)
        XCTAssertNil(locked.errors[one], "no request starts on the closed session")
        XCTAssertEqual(locked.drafts[one], "Typed two")

        let emptied = try await pressReturnWhileDictating { mic, gate in
            mic.receiveManual(" ", final: false)
            gate.store?.drafts[one] = ""
        }
        XCTAssertEqual(TurnTransport.turns, 0)
        XCTAssertEqual(emptied.messages[one]?.count, 0)
    }

    /// Without the `closed` check, the history read on the ended session reports an error.
    func testALockAfterStopReadsNoHistoryAndKeepsTheDraft() async throws {
        TurnTransport.turnStatus = 200
        TurnTransport.histories = 0
        TurnTransport.streamHeld = false
        TurnTransport.holdStream = true
        defer { TurnTransport.holdStream = false }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [TurnTransport.self]
        let gate = caches.gate()
        defer { gate.lock() }
        gate.start(NativeSession(port: 1, signer: .init(), challenge: "stop", process: Process(),
                                 input: Pipe().fileHandleForWriting, configuration: configuration), owner: "sample-key")
        let store = try caches.store(of: gate)
        store.messages[one] = []
        store.drafts[one] = "Sent words"
        let key = one
        let sending = Task { await store.send(key) }
        defer { sending.cancel() }
        for _ in 0..<250 where !TurnTransport.streamHeld { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertTrue(TurnTransport.streamHeld, "the reply stream is open")
        store.drafts[one] = "Next words"

        await store.stop(one)
        XCTAssertTrue(store.stopping.contains(one), "the server answered cancelling")
        XCTAssertTrue(store.busy.contains(one), "the stream is still open")

        gate.lock()
        XCTAssertTrue(store.stopping.contains(one), "the lock comes before the stream ends")
        for _ in 0..<250 where store.busy.contains(one) { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertFalse(store.busy.contains(one))
        XCTAssertFalse(store.stopping.contains(one))
        XCTAssertNil(store.phase[one])
        XCTAssertEqual(TurnTransport.histories, 0)
        XCTAssertFalse(store.errors[one, default: ""].contains("verify the final reply"), "no history read was tried")
        XCTAssertEqual(gate.draftBox.drafts[one], "Next words")
    }

    private func pressMicrophone(_ mic: DesktopDictation, in window: NSWindow) {
        guard let field = mic.editor?.enclosingScrollView else { return XCTFail("no editor") }
        let rect = field.convert(field.bounds, to: nil)
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            window.sendEvent(NSEvent.mouseEvent(with: type, location: NSPoint(x: rect.maxX + 25, y: rect.midY),
                modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                context: nil, eventNumber: 1, clickCount: 1, pressure: 1)!)
        }
    }

    func testOnlyInteractiveModeSendsAndAFailedSendKeepsTheWords() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [TurnTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "voice", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: configuration)
        defer { session.close(); TurnTransport.turnStatus = 200 }
        let key = ThreadKey(assistant: "izzie", thread: "t")
        for (interactive, status, sends, draft) in [(false, 200, 0, "Typed spoken"), (true, 200, 1, "Typed"),
                                                    (true, 500, 1, "Typed spoken")] {
            TurnTransport.turns = 0
            TurnTransport.turnStatus = status
            let store = ChatStore(api: .init(session: session))
            store.messages[key] = []
            store.drafts[key] = "Typed"
            await VoiceDelivery.deliver("spoken", to: key, in: store, interactive: { interactive })
            XCTAssertEqual(TurnTransport.turns, sends)
            XCTAssertEqual(store.drafts[key], draft)
        }
    }
}
