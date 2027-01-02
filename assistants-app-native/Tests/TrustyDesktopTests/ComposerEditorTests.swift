import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

private final class RefusingTransport: URLProtocol, @unchecked Sendable {
    /// #14811: the mark of each refused turn, in send order.
    nonisolated(unsafe) static var marks: [String?] = []
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        // Only a turn is refused; every other request stays open, so the fixture's threads stay in place.
        guard request.url!.path.hasSuffix("/chat/turn") else { return }
        Self.marks.append(turnMark(request))
        let response = HTTPURLResponse(url: request.url!, statusCode: 503, httpVersion: "HTTP/1.1",
                                       headerFields: ["Content-Type": "application/json"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(#"{"error":"unavailable"}"#.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

/// A live conversation without a microphone; the words come from the test.
@MainActor private final class SilentConversation: DesktopDictation {
    var sessions = 0
    var deliver: (@MainActor (String?, String?, Bool, String?) -> Void)?
    override func listenForDialogue(_ update: @escaping @MainActor (String?, String?, Bool, String?) -> Void) async throws {
        sessions += 1
        deliver = update
    }
}

/// Drives the real `DesktopView` with synthetic threads (#12453).
@MainActor final class ComposerEditorTests: XCTestCase {
    private let one = ThreadKey(assistant: "sample", thread: "one")
    private let two = ThreadKey(assistant: "sample", thread: "two")
    private var session: NativeSession!
    private var window: NSWindow!
    private var store: ChatStore!

    override func setUp() async throws {
        _ = NSApplication.shared
        RefusingTransport.marks = []
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [RefusingTransport.self]
        session = NativeSession(port: 1, signer: .init(), challenge: "editor", process: Process(),
                                input: Pipe().fileHandleForWriting, configuration: config)
        store = ChatStore(api: .init(session: session))
        store.assistants = ["sample"]
        store.defaultAgent = "sample"
        store.threads = ["one", "two"].map {
            ThreadItem(id: $0, assistant: "sample", name: "Sample thread " + $0, project: "Inbox", needs_user_input: nil, parent: nil)
        }
        for key in [one, two] {
            store.messages[key] = [Message(id: "q", fromUser: true, text: "A synthetic question."),
                                   Message(id: "a", fromUser: false, text: "A synthetic answer with enough words to fill one line.")]
        }
        store.selection = one
    }

    override func tearDown() async throws {
        window?.orderOut(nil)
        window?.contentView = nil
        session.close()
    }

    private func mount(_ appearance: NSAppearance.Name = .aqua, size: CGSize = CGSize(width: 960, height: 650),
                       chat: DesktopView? = nil) async throws {
        window = NSWindow(contentRect: CGRect(origin: CGPoint(x: -12000, y: -12000), size: size),
                          styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: appearance)
        window.contentView = NSHostingView(rootView: (chat ?? DesktopView(store: store, openSettings: {})).environment(\.scenePhase, .active))
        window.orderBack(nil)
        try await settle()
    }

    private func settle() async throws {
        try await Task.sleep(for: .milliseconds(450))
        window.contentView?.layoutSubtreeIfNeeded()
    }

    private var editor: DraftTextView {
        get throws {
            func find(_ view: NSView) -> DraftTextView? {
                if let field = view as? DraftTextView { return field }
                return view.subviews.lazy.compactMap(find).first
            }
            return try XCTUnwrap(find(try XCTUnwrap(window.contentView)))
        }
    }

    private func field() throws -> CGRect {
        let scroll = try XCTUnwrap(try editor.enclosingScrollView)
        return scroll.convert(scroll.bounds, to: nil)
    }

    private func click(_ point: CGPoint) {
        func event(_ type: NSEvent.EventType) -> NSEvent {
            NSEvent.mouseEvent(with: type, location: point, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                               windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: 1, pressure: 1)!
        }
        // The text view tracks the mouse until it reads the release from the queue.
        NSApp.postEvent(event(.leftMouseUp), atStart: false)
        window.sendEvent(event(.leftMouseDown))
        window.sendEvent(event(.leftMouseUp))
    }

    private func key(_ code: UInt16, _ text: String) throws {
        try editor.keyDown(with: NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
            windowNumber: window.windowNumber, context: nil, characters: text, charactersIgnoringModifiers: text,
            isARepeat: false, keyCode: code)!)
    }

    private func snapshot(_ name: String) throws {
        guard let folder = ProcessInfo.processInfo.environment["TRUSTY_SNAPSHOT_DIR"], let view = window.contentView,
              let image = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return }
        view.cacheDisplay(in: view.bounds, to: image)
        try image.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: folder).appending(path: name + ".png"))
    }

    func testAClickOpensTheSameEditorCentredAndEveryCloseKeepsTheDraft() async throws {
        store.drafts[one] = "First synthetic line\nSecond synthetic line"
        store.attachments[one] = [DraftAttachment(name: "notes.txt", data: Data([1]))]
        try await mount()
        let original = try editor
        let resting = try field()
        XCTAssertTrue(window.makeFirstResponder(original))
        try await settle()
        XCTAssertEqual(try field(), resting, "focus set by the app does not open the editor")

        let closes: [(String, () throws -> Void)] = [
            ("escape", { try self.key(53, "\u{1b}") }),
            ("tap outside", { self.click(CGPoint(x: 120, y: 40)) })
        ]
        for (name, close) in closes {
            click(CGPoint(x: resting.minX + 40, y: resting.midY))
            try await settle()
            let open = try field()
            XCTAssertGreaterThan(open.height, 150, name)
            XCTAssertEqual(open.midX, 480, accuracy: 2, name)
            XCTAssertEqual(open.midY, 325, accuracy: 70, name)
            XCTAssertTrue(try editor === original, "the text view, with its caret and undo, is moved and not copied")
            original.setSelectedRange(NSRange(location: 6, length: 9))
            try close()
            try await settle()
            XCTAssertEqual(try field(), resting, name)
            XCTAssertTrue(try editor === original, name)
            XCTAssertEqual(original.selectedRange(), NSRange(location: 6, length: 9), name)
            XCTAssertEqual(store.drafts[one], "First synthetic line\nSecond synthetic line", name)
            XCTAssertEqual(store.attachments[one]?.count, 1, name)
        }
    }

    func testTheOpenEditorIsNeverNarrowerThanTheBoxAtRest() async throws {
        for (size, sidebar) in [(CGSize(width: 770, height: 570), true), (CGSize(width: 960, height: 650), false),
                                (CGSize(width: 1600, height: 900), true), (CGSize(width: 2560, height: 1300), true)] {
            UserDefaults.standard.set(sidebar, forKey: "desktop.sidebarVisible")
            defer { UserDefaults.standard.removeObject(forKey: "desktop.sidebarVisible") }
            store.drafts[one] = "Synthetic"
            try await mount(size: size)
            let resting = try field()
            click(CGPoint(x: resting.minX + 40, y: resting.midY))
            try await settle()
            let open = try field()
            XCTAssertGreaterThan(open.width, resting.width, "\(size)") // the field no longer shares its row
            XCTAssertGreaterThan(open.height, resting.height * 3, "\(size)")
            XCTAssertEqual(open.midX, size.width / 2, accuracy: 8, "\(size)")
            XCTAssertGreaterThanOrEqual(open.minX, 0)
            XCTAssertLessThanOrEqual(open.maxX, size.width)
            window.orderOut(nil)
        }
        for width in stride(from: CGFloat(320), through: 3000, by: 40) {
            let rest = CGSize(width: ChatColumn(referenceWidth: DesktopComposer.maxWidth, minimumInset: 16).contentWidth(in: width), height: 48)
            let open = ComposerStage.openSize(resting: rest, window: CGSize(width: width, height: 800))
            XCTAssertGreaterThanOrEqual(open.width, rest.width)
            XCTAssertLessThanOrEqual(open.width, max(ComposerStage.widest, rest.width))
        }
    }

    /// The editor that fits its text is for the iPhone and iPad; here the size does not depend on the text.
    func testTheOpenEditorKeepsItsSizeWhateverTheTextIs() async throws {
        XCTAssertEqual(ComposerStage.openSize(resting: CGSize(width: 700, height: 48), window: CGSize(width: 960, height: 650)), CGSize(width: 944, height: 380))
        XCTAssertEqual(ComposerStage.openSize(resting: CGSize(width: 700, height: 48), window: CGSize(width: 1600, height: 1000)), CGSize(width: 1100, height: 550))
        var heights: [CGFloat] = []
        for text in ["", String(repeating: "A synthetic line\n", count: 60)] {
            store.drafts[one] = ""
            try await mount()
            let resting = try field()
            click(CGPoint(x: resting.minX + 40, y: resting.midY))
            try await settle()
            store.drafts[one] = text
            try await settle()
            heights.append(try field().height)
            window.orderOut(nil)
        }
        XCTAssertEqual(heights[0], heights[1])
        XCTAssertGreaterThan(heights[0], 200)
    }

    func testAFailedSendClosesTheEditorAndKeepsTheDraftAndThreadsKeepTheirOwn() async throws {
        store.drafts[one] = "Keep these words"
        store.drafts[two] = "Other words"
        try await mount()
        let resting = try field()
        click(CGPoint(x: resting.minX + 40, y: resting.midY))
        try await settle()
        XCTAssertGreaterThan(try field().height, 150)
        try key(36, "\r")
        for _ in 0..<100 where store.errors[one] == nil { try await Task.sleep(for: .milliseconds(20)) }
        try await settle()
        XCTAssertNotNil(store.errors[one])
        XCTAssertLessThan(try field().height, 60)
        XCTAssertEqual(store.drafts[one], "Keep these words")

        try editor.setSelectedRange(NSRange(location: 5, length: 5))
        store.selection = two
        try await settle()
        XCTAssertEqual(try editor.string, "Other words")
        store.selection = one
        try await settle()
        XCTAssertEqual(try editor.string, "Keep these words")
        XCTAssertEqual(try editor.selectedRange(), NSRange(location: 5, length: 5))
    }

    /// #14811: words dictated with the composer's microphone go marked spoken, so a dictated "yes" never
    /// grants with no Touch ID. Drives the wiring of `DesktopView` and `DesktopComposer.keepWords`.
    func testADictatedTurnKeepsItsSpokenMarkOnSend() async throws {
        let model = FakeSpeechModel()
        model.answer = .success("yes")
        let mic = FedDictation(model: model)
        let dictations = ThreadDictations()
        dictations.keep(mic, for: one, shown: true)
        try await mount(chat: DesktopView(store: store, openSettings: {}, dictations: dictations))
        let rect = try field()
        func pressMicrophone() throws { // as `ModelDictationTests` does: the button just right of the box
            for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
                window.sendEvent(try XCTUnwrap(NSEvent.mouseEvent(with: type, location: NSPoint(x: rect.maxX + 25, y: rect.midY),
                    modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                    context: nil, eventNumber: 1, clickCount: 1, pressure: 1)))
            }
        }
        try pressMicrophone()
        XCTAssertTrue(mic.speechEngine.usesModel, "the composer's own microphone records")
        try mic.hearVoice()
        try pressMicrophone()
        for _ in 0..<200 where store.drafts[one] != "yes" { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(store.drafts[one], "yes", "the model's words are in the box")
        try await settle()
        try key(36, "\r")
        for _ in 0..<200 where RefusingTransport.marks.isEmpty { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(RefusingTransport.marks, ["spoken"], "a dictated yes that goes typed skips Touch ID")
    }

    /// #13703: an utterance that waits for a reply to stop is not lost when Settings, Assets or a lock closes the chat.
    func testClosingTheChatPutsAQueuedUtteranceInItsOwnThreadsBox() async throws {
        store.drafts[one] = "Typed"
        store.busy = [one]
        let mic = SilentConversation()
        try await mount(chat: DesktopView(store: store, openSettings: {}, makeDialogueMicrophone: { mic }, handsFree: true))
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(20)) }
        try XCTUnwrap(mic.deliver)("Hey Trusty book a table", "Hey Trusty book a table", false, nil)
        for _ in 0..<200 where mic.sessions < 2 { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(mic.sessions, 2, "the utterance ended and a new one is awaited")
        XCTAssertEqual(store.drafts[one], "Typed", "the utterance is queued, not in the box yet")
        window.contentView = nil
        for _ in 0..<100 where store.drafts[one] == "Typed" { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(store.drafts[one], "Typed book a table")
        XCTAssertNil(store.drafts[two])
    }

    /// #14350: a photo in work is not lost when the thread changes or the chat closes, as a lock or Settings does.
    func testAFileInWorkSurvivesAThreadChangeAndAClosedChat() async throws {
        try await mount()
        var open = false
        store.draftBox.imports(one).start([{
            while !open { try await Task.sleep(for: .milliseconds(10)) }
            return DraftAttachment(name: "photo.jpg", data: Data([1]))
        }])
        try await settle()
        store.selection = two
        try await settle()
        window.contentView = nil
        try await settle()
        open = true
        for _ in 0..<100 where store.draftBox.importing { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(store.attachments[one]?.map(\.name), ["photo.jpg"])
        XCTAssertNil(store.attachments[two])
    }

    /// #14331: two blocks with different JSON look the same in the real conversation, so neither shows it.
    func testARequestBlockShowsNoJSONInTheConversation() async throws {
        func picture(_ json: String) async throws -> Data {
            store.messages[one] = [Message(id: "r", fromUser: false, text: "Before\n\n```ta-request\n" + json + "\n```", replyTurnID: "r")]
            try await settle()
            let view = try XCTUnwrap(window.contentView)
            let image = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: view.bounds))
            view.cacheDisplay(in: view.bounds, to: image)
            return try XCTUnwrap(image.representation(using: .png, properties: [:]))
        }
        try await mount()
        let first = try await picture(#"{"id": "alpha"}"#)
        let second = try await picture(#"{"fields": [1, 2, 3], "question": 7}"#)
        XCTAssertEqual(first, second)
        let question = try await picture(#"{"id":"r","question":"Which slot?","fields":[{"name":"n","label":"Note","kind":"text","required":false}]}"#)
        XCTAssertNotEqual(first, question, "a good question is told apart from a block that cannot be read")
    }

    /// Writes images only when `TRUSTY_SNAPSHOT_DIR` names a folder.
    func testTheEditorRendersInLightAndDark() async throws {
        store.drafts[one] = "Synthetic draft for the editor.\n\nIt has several lines, so the larger box shows its room.\n- first point\n- second point"
        store.attachments[one] = [DraftAttachment(name: "sample.txt", data: Data([1]))]
        for (name, appearance) in [("light", NSAppearance.Name.aqua), ("dark", .darkAqua)] {
            try await mount(appearance)
            try snapshot("mac-\(name)-closed")
            let resting = try field()
            click(CGPoint(x: resting.minX + 40, y: resting.midY))
            try await settle()
            XCTAssertGreaterThan(try field().height, resting.height + 40)
            try snapshot("mac-\(name)-open")
            window.orderOut(nil)
        }
    }
}
