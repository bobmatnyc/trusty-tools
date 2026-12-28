import SwiftUI
import UIKit
import XCTest
@testable import Trusty

private final class SilentMac: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {}
    override func stopLoading() {}
}

/// Why: a tap on the message box opens a centred editor (#12453) that must not lose or hide the draft.
/// What: hosts the real `PhoneChat` with synthetic threads; a bottom safe-area inset stands in for the keyboard.
/// Test: this file. The images go to the app's temporary folder and the test's attachments.
@MainActor final class PhoneComposerEditorTests: XCTestCase {
    private let one = ThreadKey(assistant: "sample", thread: "one")
    private let two = ThreadKey(assistant: "sample", thread: "two")
    private var window: UIWindow!

    private func fixture() -> ChatStore {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [SilentMac.self]
        let session = NativeSession(key: .simulator(.init()), base: URL(string: "https://fixture.invalid/api")!,
                                    challenge: "fixture", configuration: config)
        let store = ChatStore(api: ChatAPI(session: session))
        store.assistants = ["sample"]
        store.threads = ["one", "two"].map {
            ThreadItem(id: $0, assistant: "sample", name: "Sample thread " + $0, project: "Inbox", needs_user_input: nil, parent: nil)
        }
        for key in [one, two] {
            store.messages[key] = [Message(id: "q", fromUser: true, text: "A synthetic question."),
                                   Message(id: "a", fromUser: false, text: "A synthetic answer with enough words for two lines.")]
        }
        store.selection = one
        return store
    }

    private func mount(_ store: ChatStore, style: UIUserInterfaceStyle = .light, textSize: DynamicTypeSize = .large, size: CGSize? = nil,
                       voice: PhoneVoice? = nil) async throws -> UIHostingController<AnyView> {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let chat = PhoneChat(store: store, assets: {}, settings: {}, picture: AvatarPicture(file: .temporaryDirectory.appending(path: "none.jpg")),
                             voiceChat: PhoneVoiceChat(voice: voice))
            .dynamicTypeSize(textSize).foregroundStyle(Foundry.text).background(Foundry.canvas).tint(Foundry.accent)
        let host = UIHostingController(rootView: AnyView(chat))
        window = UIWindow(windowScene: scene)
        if let size { window.frame = CGRect(origin: .zero, size: size) }
        window.overrideUserInterfaceStyle = style
        window.rootViewController = host
        window.makeKeyAndVisible()
        if let size { window.frame = CGRect(origin: .zero, size: size) }
        try await settle()
        return host
    }

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    private func settle() async throws { try await Task.sleep(for: .milliseconds(700)) }

    private func field() throws -> PhoneDraftEditor.Editor {
        func find(_ view: UIView) -> PhoneDraftEditor.Editor? {
            if let field = view as? PhoneDraftEditor.Editor { return field }
            return view.subviews.lazy.compactMap(find).first
        }
        return try XCTUnwrap(find(window))
    }

    private func frame() throws -> CGRect { let view = try field(); return view.convert(view.bounds, to: window) }

    /// The box keeps the focus, and the simulator's own keyboard would make it smaller; the inset stands in for it.
    private func withoutKeyboard(_ view: UITextView) {
        view.inputView = UIView()
        view.inputAssistantItem.leadingBarButtonGroups = []
        view.inputAssistantItem.trailingBarButtonGroups = []
        view.reloadInputViews()
    }

    /// The recognizer's own action: XCTest cannot create touches in a unit test.
    private func tapField() throws {
        let view = try field()
        defer { withoutKeyboard(view) }
        let coordinator = try XCTUnwrap(view.delegate as? PhoneDraftEditor.Coordinator)
        let tap = try XCTUnwrap(view.gestureRecognizers?.compactMap { $0 as? UITapGestureRecognizer }.first { $0.delegate === coordinator })
        coordinator.tapped(tap)
    }

    private func snapshot(_ name: String) throws {
        let image = UIGraphicsImageRenderer(bounds: window.bounds).image { _ in window.drawHierarchy(in: window.bounds, afterScreenUpdates: true) }
        let idiom = UIDevice.current.userInterfaceIdiom == .pad ? "ipad" : "iphone"
        try XCTUnwrap(image.pngData()).write(to: FileManager.default.temporaryDirectory.appending(path: "editor-\(idiom)-\(name).png"))
        let attachment = XCTAttachment(image: image)
        attachment.name = "editor-\(idiom)-\(name)"
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    func testATapOpensTheSameEditorAboveTheKeyboardAndClosingKeepsTheDraft() async throws {
        let store = fixture()
        store.drafts[one] = "First synthetic line\nSecond synthetic line"
        store.attachments[one] = [DraftAttachment(name: "notes.txt", data: Data([1]))]
        let host = try await mount(store)
        let original = try field()
        let resting = try frame()
        original.becomeFirstResponder()
        try await settle()
        XCTAssertLessThan(try frame().height, 100, "focus set by the app does not open the editor")

        try tapField()
        try await settle()
        XCTAssertTrue(original.isFirstResponder)
        // Three lines, not a fixed large size: the owner found the old one too big.
        // On a narrow phone the two lines take three at rest, because the buttons stand beside them.
        if window.bounds.width > 380 { XCTAssertGreaterThan(try frame().height, resting.height) }
        XCTAssertGreaterThanOrEqual(try frame().height, resting.height)
        XCTAssertEqual(try frame().height, try line() * 3, accuracy: 2)
        XCTAssertGreaterThan(try frame().width, resting.width)
        XCTAssertEqual(try frame().midX, window.bounds.midX, accuracy: 2)
        original.selectedRange = NSRange(location: 6, length: 9)

        // The height a phone keyboard takes; then the same box on its side.
        host.additionalSafeAreaInsets.bottom = 336
        try await settle()
        let raised = try frame()
        XCTAssertGreaterThanOrEqual(raised.height, try line() * 3 - 1)
        XCTAssertLessThan(raised.maxY + 50, window.bounds.height - 336, "text and Send stay above the keyboard")
        host.additionalSafeAreaInsets.bottom = 0

        XCTAssertNotNil(original.escape)
        original.escape?()
        try await settle()
        XCTAssertTrue(try field() === original)
        XCTAssertEqual(try frame().height, resting.height, accuracy: 1)
        XCTAssertFalse(original.isFirstResponder, "closing puts the keyboard away")
        XCTAssertEqual(original.selectedRange, NSRange(location: 6, length: 9))
        XCTAssertEqual(store.drafts[one], "First synthetic line\nSecond synthetic line")
        XCTAssertEqual(store.attachments[one]?.count, 1)
    }

    private func line() throws -> CGFloat { try XCTUnwrap(try field().font).lineHeight }

    /// The caret stands in the part of the text that is shown.
    private func seesCaret(_ what: String, line: UInt = #line) async throws {
        let view = try field(), end = try XCTUnwrap(view.selectedTextRange).end
        func seen() -> Bool { view.caretRect(for: end).minY >= view.bounds.minY - 2 && view.caretRect(for: end).maxY <= view.bounds.maxY + 2 }
        // The system may scroll with an animation.
        for _ in 0..<10 where !seen() { try await Task.sleep(for: .milliseconds(50)) }
        let caret = view.caretRect(for: end)
        XCTAssertTrue(seen(),
                      "\(what): caret \(caret.minY) to \(caret.maxY), shown \(view.bounds.minY) to \(view.bounds.maxY), text \(view.contentSize.height), focus \(view.isFirstResponder), opened \(view.escape != nil), scrolls \(view.isScrollEnabled)", line: line)
    }

    /// An update can wait from before the focus and run during the call that takes it or after it, with the old `editing`.
    /// A tap takes the focus before it opens; the other order stands for any animated change of the box that waits then.
    func testAnUpdateThatWaitsDuringTheTapLeavesTheFocus() async throws {
        for waiting in ["the opening", "a reply"] {
            let store = fixture()
            _ = try await mount(store)
            let view = try field()
            if waiting == "the opening" {
                try XCTUnwrap(view.delegate as? PhoneDraftEditor.Coordinator).owner.tapped()
                XCTAssertTrue(view.becomeFirstResponder())
                withoutKeyboard(view)
            } else {
                store.messages[one]?.append(Message(id: "b", fromUser: false, text: "The next words of a reply."))
                try tapField()
            }
            try await settle()
            XCTAssertTrue(view.isFirstResponder, "the focus is lost to an update: " + waiting)
            XCTAssertNotNil(view.escape, "the editor is open: " + waiting)
            window.isHidden = true
        }
    }

    /// The box is closed before any update showed that it was open.
    func testClosingRightAfterTheTapPutsTheKeyboardAway() async throws {
        _ = try await mount(fixture())
        let view = try field()
        try tapField()
        XCTAssertTrue(view.isFirstResponder)
        try XCTUnwrap(view.delegate as? PhoneDraftEditor.Coordinator).owner.escape()
        try await settle()
        XCTAssertFalse(view.isFirstResponder, "the app closed the box")
        XCTAssertNil(view.escape, "the editor is closed")
    }

    func testTheEditorGrowsWithTheTextAndThenScrollsWithTheCaretInSight() async throws {
        let store = fixture()
        let host = try await mount(store)
        let original = try field()
        try tapField()
        try await settle()
        XCTAssertTrue(original.isFirstResponder, "one tap gives the focus")
        XCTAssertEqual(try frame().height, try line() * 3, accuracy: 2, "empty")
        original.insertText("one\ntwo\nthree\nfour\nfive")
        try await settle()
        XCTAssertEqual(try frame().height, try line() * 5, accuracy: 2)
        XCTAssertEqual(original.contentOffset.y, 0, accuracy: 1, "a text that fits is shown from its first line")
        try await seesCaret("five lines")
        // As a person types: the box is laid out after each line, on the way to its full height and beyond.
        for row in 6...36 {
            original.insertText("\nline \(row)")
            try await Task.sleep(for: .milliseconds(50))
            try await seesCaret("line \(row) typed")
        }
        // As a paste: many lines before the next layout.
        original.insertText((37...80).map { "\nline \($0)" }.joined())
        try await settle()
        try await seesCaret("pasted")
        let most = try frame().height
        XCTAssertLessThan(most, original.contentSize.height, "the text scrolls")
        XCTAssertLessThan(most, window.bounds.height * 0.75)
        host.additionalSafeAreaInsets.bottom = 336
        try await settle()
        XCTAssertLessThan(try frame().height, most)
        try await seesCaret("the keyboard makes the box smaller")
        XCTAssertTrue(try field() === original)
    }

    func testUndoAndSelectionOutliveEveryChangeOfTheSize() async throws {
        let store = fixture()
        store.attachments[one] = [DraftAttachment(name: "notes.txt", data: Data([1]))]
        _ = try await mount(store)
        let original = try field(), file = store.attachments[one]?.first?.id
        original.insertText("first")
        try await settle()
        try tapField()
        try await settle()
        original.insertText("\n2\n3\n4\n5\n6")
        try await settle()
        let undo = try XCTUnwrap(original.undoManager)
        for _ in 0..<10 where undo.canUndo { undo.undo() }
        try await settle()
        XCTAssertEqual(original.text, "", "all that was typed, at rest and opened, can be taken back")
        XCTAssertEqual(store.drafts[one], "")
        original.insertText("1\n2\n3\n4\n5")
        original.selectedRange = NSRange(location: 2, length: 3)
        original.escape?()
        try await settle()
        XCTAssertTrue(try field() === original)
        XCTAssertEqual(original.selectedRange, NSRange(location: 2, length: 3))
        XCTAssertEqual(store.attachments[one]?.first?.id, file)
        XCTAssertEqual(store.drafts[one], "1\n2\n3\n4\n5")
    }

    /// Name, window and height of a keyboard.
    private var shapes: [(String, CGSize, CGFloat)] {
        UIDevice.current.userInterfaceIdiom == .pad
            ? [("portrait", CGSize(width: 820, height: 1180), 360), ("landscape", CGSize(width: 1180, height: 820), 420)]
            : [("se", CGSize(width: 375, height: 667), 260), ("se-landscape", CGSize(width: 667, height: 375), 200),
               ("large", CGSize(width: 440, height: 956), 336), ("large-landscape", CGSize(width: 956, height: 440), 210)]
    }

    /// How many pixels of a colour are drawn in an area, and the frame around them. SwiftUI gives a unit test
    /// no view for a button or a label.
    private func drawn(_ colour: [Int], within limit: Int, scale: CGFloat, in area: CGRect, except: CGRect = .null) throws -> (count: Int, frame: CGRect?) {
        let format = UIGraphicsImageRendererFormat()
        format.scale = scale
        let image = UIGraphicsImageRenderer(bounds: window.bounds, format: format).image { _ in window.drawHierarchy(in: window.bounds, afterScreenUpdates: true) }
        let picture = try XCTUnwrap(image.cgImage), width = picture.width, height = picture.height
        var pixels = [UInt8](repeating: 0, count: width * height * 4)
        let space = try XCTUnwrap(CGColorSpace(name: CGColorSpace.sRGB))
        try pixels.withUnsafeMutableBytes { bytes in
            let context = try XCTUnwrap(CGContext(data: bytes.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
                                                  space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
            context.draw(picture, in: CGRect(x: 0, y: 0, width: width, height: height))
        }
        var found: CGRect?, count = 0
        for y in max(0, Int(area.minY * scale))..<min(height, Int(area.maxY * scale)) {
            for x in max(0, Int(area.minX * scale))..<min(width, Int(area.maxX * scale)) {
                let at = (y * width + x) * 4
                guard abs(Int(pixels[at]) - colour[0]) < limit, abs(Int(pixels[at + 1]) - colour[1]) < limit, abs(Int(pixels[at + 2]) - colour[2]) < limit else { continue }
                let point = CGRect(x: CGFloat(x) / scale, y: CGFloat(y) / scale, width: 1 / scale, height: 1 / scale)
                guard !except.contains(point.origin) else { continue }
                count += 1
                found = found?.union(point) ?? point
            }
        }
        return (count, found)
    }

    /// The disc of a ready Send button: outside the text only that disc has the plain Foundry.accent, because the scrim darkens the chat.
    private func sendDisc(in area: CGRect? = nil) throws -> CGRect? {
        let text = try frame().insetBy(dx: -4, dy: -4)
        return try drawn([0xb7, 0x41, 0x0e], within: 12, scale: 1, in: area ?? window.bounds, except: text).frame
    }

    private func scrollViews(_ view: UIView) -> [UIScrollView] {
        ((view as? UIScrollView).map { [$0] } ?? []) + view.subviews.flatMap { scrollViews($0) }
    }

    /// The row of files: the scroll view inside the one of the notes.
    private func strip() throws -> UIScrollView {
        try XCTUnwrap(scrollViews(window).first { !($0 is UITextView) && $0.bounds.height < 100 && notes(around: $0) != nil }, "no row of files")
    }

    private func notes(around view: UIView) -> UIScrollView? {
        var next = view.superview
        while let one = next {
            if let found = one as? UIScrollView { return found }
            next = one.superview
        }
        return nil
    }

    /// The system blurs a scroll view at the top of the window; the files beside the X were a grey smear.
    func testTheFilesAreSharpInEveryShape() async throws {
        for (shape, size, keyboard) in shapes {
            let store = fixture()
            store.attachments[one] = [DraftAttachment(name: "sample.txt", data: Data([1]))]
            let host = try await mount(store, size: size)
            let bars = window.safeAreaInsets
            host.additionalSafeAreaInsets = UIEdgeInsets(top: -bars.top, left: -bars.left, bottom: keyboard - bars.bottom, right: -bars.right)
            try tapField()
            try await settle()
            let row = try strip(), files = row.convert(row.bounds, to: window)
            // Foundry.text in the light look. Sharp, the mark and its word have over 700 such pixels; blurred, none.
            XCTAssertGreaterThan(try drawn([0x2b, 0x1c, 0x12], within: 40, scale: 3, in: files).count, 200, "the files are blurred, " + shape)
            window.isHidden = true
        }
    }

    func testSendIsSeenAboveTheKeyboardInTheRealChat() async throws {
        for (shape, size, keyboard) in shapes {
            for textSize in [DynamicTypeSize.large, .accessibility5] {
                let store = fixture()
                store.drafts[one] = String(repeating: "A synthetic sentence for the box. ", count: 40)
                store.attachments[one] = [DraftAttachment(name: "sample.txt", data: Data([1]))]
                let host = try await mount(store, textSize: textSize, size: size)
                let bars = window.safeAreaInsets
                host.additionalSafeAreaInsets = UIEdgeInsets(top: -bars.top, left: -bars.left, bottom: keyboard - bars.bottom, right: -bars.right)
                try tapField()
                try await settle()
                let what = "\(shape), \(textSize)"
                let disc = try XCTUnwrap(try sendDisc(), "Send is not drawn, " + what)
                // 36 points; the arrow of the largest text covers a part of the edge.
                XCTAssertTrue((28...38).contains(disc.width) && (28...38).contains(disc.height), "Send is cut: \(disc), " + what)
                XCTAssertGreaterThanOrEqual(disc.minY, 0, "Send is over the top, " + what)
                XCTAssertLessThanOrEqual(disc.maxY, size.height - keyboard, "Send is under the keyboard, " + what)
                window.isHidden = true
            }
        }
    }

    /// The notes do not scroll at rest; the row of files in them still does. Sixteen files are more than one message takes,
    /// so that the row is wider than the box of an iPad too.
    func testManyFilesCanBeSwipedSidewaysAtRestAndOpened() async throws {
        let store = fixture()
        store.attachments[one] = (1...16).map { DraftAttachment(name: "sample-\($0).txt", data: Data([1])) }
        _ = try await mount(store)
        XCTAssertGreaterThan(try strip().contentSize.width, try strip().bounds.width + 1, "the row is not wider than the box")
        XCTAssertTrue(try strip().isScrollEnabled, "the files cannot be swiped at rest")
        XCTAssertFalse(try XCTUnwrap(notes(around: try strip())).isScrollEnabled, "the notes stand still at rest")
        try tapField()
        try await settle()
        XCTAssertTrue(try strip().isScrollEnabled, "the files cannot be swiped in the opened editor")
    }

    // MARK: What the voice says above the text (#14217, #14218)

    /// The app keeps a "yes" right after a reply that says yes, and notes why.
    private func makeNote(_ voice: PhoneVoice) {
        voice.setPlayback(active: true, text: "Say yes.")
        voice.stop()
        voice.simulateRecognition(["yes"], mode: .awake)
        voice.simulateTurnEnd()
        voice.stop()
        XCTAssertEqual(voice.note, PhoneReplyEcho.note)
    }

    /// The microphone never opens, so the start lasts as long as the test. Release `microphone` at the end.
    private func makeVoice(_ microphone: MadeUpMicrophone) -> PhoneVoice {
        microphone.holdsOpen = true
        let voice = PhoneVoice(microphone: microphone)
        voice.startLimits = (.seconds(60), .seconds(60))
        return voice
    }

    /// The notes at rest: the only scroll view that does not scroll. Nil when they are not shown.
    private func restingNotes() -> UIScrollView? {
        scrollViews(window).first { !($0 is UITextView) && !$0.isScrollEnabled }
    }

    /// The frame around the words in the notes, in Foundry.secondary of the light look.
    private func wordsInNotes(_ what: String) throws -> CGRect {
        let notes = try XCTUnwrap(restingNotes(), "the notes are not shown: " + what)
        return try XCTUnwrap(try drawn([0x6e, 0x58, 0x43], within: 30, scale: 3, in: notes.convert(notes.bounds, to: window)).frame, "the notes are empty: " + what)
    }

    func testTheVoiceNoteAndTheStartEachShowTheNotes() async throws {
        let store = fixture(), microphone = MadeUpMicrophone(), voice = makeVoice(microphone)
        defer { voice.stop(); microphone.release() }
        store.drafts[one] = "Keep these words"
        _ = try await mount(store, voice: voice)
        XCTAssertNil(restingNotes(), "nothing to say")

        makeNote(voice)
        try await settle()
        XCTAssertNil(voice.issue)
        XCTAssertEqual(voice.sign, .off)
        let note = try wordsInNotes("the voice note")
        XCTAssertGreaterThan(note.width, 250, "the long sentence")
        voice.clearNote()
        try await settle()
        XCTAssertNil(restingNotes(), "the note is gone")

        voice.dictate()
        try await settle()
        XCTAssertNil(voice.issue)
        XCTAssertNil(voice.note)
        XCTAssertEqual(voice.sign, .starting)
        let start = try wordsInNotes("the start")
        XCTAssertTrue((60...200).contains(start.width), "the two words, not the note: \(start)")
        store.drafts[one] = ""
        try await settle()
        XCTAssertNil(restingNotes(), "the placeholder says it in an empty box")
        store.drafts[one] = "Keep these words"
        voice.stop()
        try await settle()
        XCTAssertNil(restingNotes(), "the start is over")
    }

    /// The lowest of the shapes with the largest text and files. What the voice says must not push out the text or Send.
    func testTheVoiceLinesLeaveTheTextAndSendOnALowScreen() async throws {
        let (shape, size, keyboard) = try XCTUnwrap(shapes.min { $0.1.height - $0.2 < $1.1.height - $1.2 })
        for (name, noted, starting) in [("note", true, false), ("start", false, true), ("both", true, true)] {
            let store = fixture(), microphone = MadeUpMicrophone(), voice = makeVoice(microphone), what = shape + ", " + name
            defer { voice.stop(); microphone.release() }
            store.drafts[one] = String(repeating: "A synthetic sentence for the box. ", count: 40)
            store.attachments[one] = [DraftAttachment(name: "sample.txt", data: Data([1]))]
            if noted { makeNote(voice) }
            if starting { voice.dictate() }
            let host = try await mount(store, textSize: .accessibility5, size: size, voice: voice)
            let bars = window.safeAreaInsets
            host.additionalSafeAreaInsets = UIEdgeInsets(top: -bars.top, left: -bars.left, bottom: keyboard - bars.bottom, right: -bars.right)
            try tapField()
            try await settle()
            XCTAssertEqual(voice.note != nil, noted, what)
            XCTAssertEqual(voice.sign == .starting, starting, what)
            let free = size.height - keyboard, text = try frame()
            XCTAssertGreaterThanOrEqual(text.minY, 0, what)
            XCTAssertLessThanOrEqual(text.maxY, free, what)
            XCTAssertGreaterThan(text.height, 19, what)
            XCTAssertGreaterThan(text.width, 60, what)
            // Only the end of the row: the turning mark of the start has the colour of Send too.
            let end = (size.width + ComposerStage.openSize(resting: .zero, window: size).width) / 2
            let disc = try XCTUnwrap(try sendDisc(in: CGRect(x: end - 54, y: 0, width: 54, height: size.height)), "Send is not drawn, " + what)
            XCTAssertTrue((28...38).contains(disc.width) && (28...38).contains(disc.height), "Send is cut: \(disc), " + what)
            XCTAssertLessThanOrEqual(disc.maxY, free, "Send is under the keyboard, " + what)
            let files = try strip(), area = try XCTUnwrap(notes(around: files)), shown = area.convert(area.bounds, to: window)
            XCTAssertGreaterThan(shown.height, 40, what)
            XCTAssertLessThanOrEqual(shown.maxY, text.minY + 0.5, "the notes cover the text, " + what)
            XCTAssertTrue(area.isScrollEnabled, "the files cannot be reached, " + what)
            XCTAssertLessThanOrEqual(files.convert(files.bounds, to: area).maxY, area.contentSize.height + 1, "the files cannot be reached, " + what)
            try snapshot("voice-" + shape + "-" + name)
            window.isHidden = true
        }
    }

    /// The empty editor, a long text and files, each with and without the height of a keyboard. The look is judged from them.
    func testTheEditorInTheShapesOfTheDevices() async throws {
        for (shape, size, keyboard) in shapes {
            for (look, textSize) in [("text", DynamicTypeSize.large), ("largest", .accessibility5)] {
                for (draft, words, files) in [("empty", "", false), ("files", "", true), ("long", String(repeating: "A synthetic sentence for the box. ", count: 40), true)] {
                    let store = fixture()
                    store.drafts[one] = words
                    if files { store.attachments[one] = [DraftAttachment(name: "sample.txt", data: Data([1]))] }
                    let host = try await mount(store, textSize: textSize, size: size)
                    // The bars of the simulator are not those of the shape.
                    let bars = window.safeAreaInsets
                    host.additionalSafeAreaInsets = UIEdgeInsets(top: -bars.top, left: -bars.left, bottom: -bars.bottom, right: -bars.right)
                    try tapField()
                    try await settle()
                    for (name, inset) in [("", CGFloat(0)), ("-keyboard", keyboard)] {
                        host.additionalSafeAreaInsets.bottom = inset - bars.bottom
                        try await settle()
                        let shown = try frame(), what = "\(shape)-\(look)-\(draft)\(name)"
                        XCTAssertGreaterThanOrEqual(shown.minY, 0, what)
                        XCTAssertLessThanOrEqual(shown.maxY, size.height - inset, what)
                        try snapshot("shape-" + what)
                    }
                    window.isHidden = true
                }
            }
        }
    }

    /// #14351: photos and files share one button, so the field keeps the width it had with the paperclip alone.
    func testTheAttachMenuTakesNoWidthFromTheTextField() async throws {
        try XCTSkipIf(UIDevice.current.userInterfaceIdiom == .pad, "an iPad has other margins")
        for width in [CGFloat(320), 375, 440] {
            let store = fixture(), microphone = MadeUpMicrophone(), voice = makeVoice(microphone)
            defer { voice.stop(); microphone.release() }
            _ = try await mount(store, size: CGSize(width: width, height: 667), voice: voice)
            // Padding 10, attach 36, spaces 8; then three controls of 44 with their spaces.
            let rest = PhoneChat.composerWidth(in: width, padInset: nil) - 10 - 36 - 8 - 140
            XCTAssertEqual(try frame().width, rest, accuracy: 1, "at rest, \(width)")
            voice.simulateRecognition([], mode: .awake) // Nothing is said, so nothing is sent.
            try await settle()
            XCTAssertEqual(try frame().width, rest - 48, accuracy: 1, "in a voice conversation, with a fourth control, \(width)")
            window.isHidden = true
        }
    }

    func testTheOpenEditorIsWiderThanTheBoxOnEveryScreen() {
        for (width, inset) in [(320, nil), (390, nil), (440, nil), (932, nil), (507, 32), (744, 64), (820, 64), (1024, 64), (1376, 64)] as [(CGFloat, CGFloat?)] {
            let rest = CGSize(width: PhoneChat.composerWidth(in: width, padInset: inset), height: 66)
            let open = ComposerStage.openSize(resting: rest, window: CGSize(width: width, height: 800))
            XCTAssertGreaterThan(open.width, rest.width, "\(width)")
            XCTAssertEqual(open.height, 440, accuracy: 0.1, "the most it grows to is the size it always had, \(width)")
            XCTAssertLessThanOrEqual(open.width, width - 2 * ComposerStage.margin)
        }
    }

    func testEachThreadKeepsItsOwnTextAndSelection() async throws {
        let store = fixture()
        store.drafts = [one: "Keep these words", two: "Other words"]
        _ = try await mount(store)
        try tapField()
        try await settle()
        try field().selectedRange = NSRange(location: 5, length: 5)
        store.selection = two
        try await settle()
        XCTAssertEqual(try field().text, "Other words")
        XCTAssertLessThan(try frame().height, 100, "a thread change closes the editor")
        store.selection = one
        try await settle()
        XCTAssertEqual(try field().text, "Keep these words")
        XCTAssertEqual(try field().selectedRange, NSRange(location: 5, length: 5))
    }

    /// #14350: a photo in work is not lost when the thread changes or the chat closes, as a lock or Settings does.
    func testAFileInWorkSurvivesAThreadChangeAndAClosedChat() async throws {
        let store = fixture()
        _ = try await mount(store)
        var open = false
        store.draftBox.imports(one).start([{
            while !open { try await Task.sleep(for: .milliseconds(10)) }
            return DraftAttachment(name: "photo.jpg", data: Data([1]))
        }])
        try await settle()
        store.selection = two
        try await settle()
        window.rootViewController = UIViewController()
        try await settle()
        open = true
        for _ in 0..<100 where store.draftBox.importing { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(store.attachments[one]?.map(\.name), ["photo.jpg"])
        XCTAssertNil(store.attachments[two])
    }

    /// #14331: two blocks with different JSON look the same in the real conversation, so neither shows it.
    func testARequestBlockShowsNoJSONInTheConversation() async throws {
        let store = fixture()
        func picture(_ json: String) async throws -> Data {
            store.messages[one] = [Message(id: "r", fromUser: false, text: "Before\n\n```ta-request\n" + json + "\n```", replyTurnID: "r")]
            try await settle()
            let image = UIGraphicsImageRenderer(bounds: window.bounds).image { _ in window.drawHierarchy(in: window.bounds, afterScreenUpdates: true) }
            return try XCTUnwrap(image.pngData())
        }
        _ = try await mount(store)
        let first = try await picture(#"{"id": "alpha"}"#)
        let second = try await picture(#"{"fields": [1, 2, 3], "question": 7}"#)
        XCTAssertEqual(first, second)
        let question = try await picture(#"{"id":"r","question":"Which slot?","fields":[{"name":"n","label":"Note","kind":"text","required":false}]}"#)
        XCTAssertNotEqual(first, question, "a good question is told apart from a block that cannot be read")
    }

    func testTheEditorRendersInLightDarkAndLargeText() async throws {
        for (name, style, size) in [("light", UIUserInterfaceStyle.light, DynamicTypeSize.large), ("dark", .dark, .large),
                                    ("large-text", .light, .accessibility2)] {
            let store = fixture()
            store.drafts[one] = "Synthetic draft for the editor.\n\nIt has several lines, so the larger box shows its room."
            store.attachments[one] = [DraftAttachment(name: "sample.txt", data: Data([1]))]
            let host = try await mount(store, style: style, textSize: size)
            try snapshot(name + "-closed")
            try tapField()
            try await settle()
            XCTAssertGreaterThanOrEqual(try frame().height, try line() * 3 - 1, name) // As high as its text, not a fixed 90.
            try snapshot(name + "-open")
            host.additionalSafeAreaInsets.bottom = 336
            try await settle()
            XCTAssertGreaterThan(try frame().height, 30, name)
            try snapshot(name + "-open-keyboard-space")
            window.isHidden = true
        }
    }
}
