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

    private func mount(_ store: ChatStore, style: UIUserInterfaceStyle = .light, textSize: DynamicTypeSize = .large, size: CGSize? = nil) async throws -> UIHostingController<AnyView> {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let chat = PhoneChat(store: store, assets: {}, settings: {}, picture: AvatarPicture(file: .temporaryDirectory.appending(path: "none.jpg")),
                             voiceChat: PhoneVoiceChat())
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

    /// The recognizer's own action: XCTest cannot create touches in a unit test.
    private func tapField() throws {
        let view = try field()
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
        XCTAssertGreaterThan(try frame().height, resting.height)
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

    /// Whether the caret stands in the part of the text that is shown.
    private func caretIsSeen() throws -> Bool {
        let view = try field()
        let caret = view.caretRect(for: try XCTUnwrap(view.selectedTextRange).end)
        return caret.minY >= view.bounds.minY - 2 && caret.maxY <= view.bounds.maxY + 2
    }

    func testTheEditorGrowsWithTheTextAndThenScrollsWithTheCaretInSight() async throws {
        let store = fixture()
        let host = try await mount(store)
        let original = try field()
        try tapField()
        try await settle()
        XCTAssertEqual(try frame().height, try line() * 3, accuracy: 2, "empty")
        original.insertText("one\ntwo\nthree\nfour\nfive")
        try await settle()
        XCTAssertEqual(try frame().height, try line() * 5, accuracy: 2)
        XCTAssertEqual(original.contentOffset.y, 0, accuracy: 1, "a text that fits is shown from its first line")
        XCTAssertTrue(try caretIsSeen())
        for row in 6...80 { original.insertText("\nline \(row)") }
        try await settle()
        let most = try frame().height
        XCTAssertLessThan(most, original.contentSize.height, "the text scrolls")
        XCTAssertLessThan(most, window.bounds.height * 0.75)
        XCTAssertTrue(try caretIsSeen())
        host.additionalSafeAreaInsets.bottom = 336
        try await settle()
        XCTAssertLessThan(try frame().height, most)
        XCTAssertTrue(try caretIsSeen(), "the keyboard makes the box smaller")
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

    /// The disc of a ready Send button as it is drawn: outside the text only that disc has the plain accent colour,
    /// because the scrim darkens the chat. SwiftUI gives a unit test no view for the button.
    private func sendDisc() throws -> CGRect? {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let image = UIGraphicsImageRenderer(bounds: window.bounds, format: format).image { _ in window.drawHierarchy(in: window.bounds, afterScreenUpdates: true) }
        let picture = try XCTUnwrap(image.cgImage), width = picture.width, height = picture.height
        var pixels = [UInt8](repeating: 0, count: width * height * 4)
        let space = try XCTUnwrap(CGColorSpace(name: CGColorSpace.sRGB))
        try pixels.withUnsafeMutableBytes { bytes in
            let context = try XCTUnwrap(CGContext(data: bytes.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
                                                  space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
            context.draw(picture, in: CGRect(x: 0, y: 0, width: width, height: height))
        }
        let text = try frame().insetBy(dx: -4, dy: -4)
        var found: CGRect?
        for y in 0..<height {
            for x in 0..<width where !text.contains(CGPoint(x: x, y: y)) {
                let at = (y * width + x) * 4
                // Foundry.accent in the light look.
                guard abs(Int(pixels[at]) - 0xb7) < 12, abs(Int(pixels[at + 1]) - 0x41) < 12, abs(Int(pixels[at + 2]) - 0x0e) < 12 else { continue }
                let point = CGRect(x: x, y: y, width: 1, height: 1)
                found = found?.union(point) ?? point
            }
        }
        return found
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
        func strip() throws -> UIScrollView {
            func all(_ view: UIView) -> [UIScrollView] { ((view as? UIScrollView).map { [$0] } ?? []) + view.subviews.flatMap(all) }
            return try XCTUnwrap(all(window).first { !($0 is UITextView) && $0.bounds.height < 100 && $0.contentSize.width > $0.bounds.width + 1 }, "no row of files wider than the box")
        }
        XCTAssertTrue(try strip().isScrollEnabled, "the files cannot be swiped at rest")
        let around = sequence(first: try strip() as UIView, next: \.superview).dropFirst().compactMap { $0 as? UIScrollView }.first
        XCTAssertFalse(try XCTUnwrap(around).isScrollEnabled, "the notes stand still at rest")
        try tapField()
        try await settle()
        XCTAssertTrue(try strip().isScrollEnabled, "the files cannot be swiped in the opened editor")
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
