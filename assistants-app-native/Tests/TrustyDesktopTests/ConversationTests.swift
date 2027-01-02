import AppKit
import SwiftUI
import UniformTypeIdentifiers
import XCTest
@testable import TrustyDesktop

@MainActor @Observable private final class VoiceTestDraft { var text = "" }

@MainActor
final class ConversationTests: XCTestCase {
    func testTurnReportsClientSeparatelyFromPrompt() throws {
        let turn = ChatAPI.TurnSubmission(text: "Which client?", thread_id: "t1",
                                          attachments: [], client_surface: ChatAPI.clientSurface, input: .typed)
        let data = try JSONEncoder().encode(turn)
        let fields = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(fields["client_surface"] as? String, "macos")
        XCTAssertEqual(fields["text"] as? String, "Which client?")
        XCTAssertEqual(fields["input"] as? String, "typed") // #14811: the chat server's exact values
        XCTAssertEqual(ChatAPI.TurnInput.spoken.rawValue, "spoken")
    }

    func testTypingKeepsInsertionPointInsideComposer() async throws {
        let draft = VoiceTestDraft()
        struct Fixture: View {
            let draft: VoiceTestDraft
            var body: some View {
                ChatColumn(referenceWidth: 720, minimumInset: 16) {
                    DesktopComposer(draft: Binding(get: { draft.text }, set: { draft.text = $0 }),
                                    pointSize: 16, action: .send(!draft.text.isEmpty),
                                    accent: .accentColor, send: {}, stop: {})
                }
            }
        }
        let host = NSHostingView(rootView: VStack { Spacer(); Fixture(draft: draft) }.frame(width: 850, height: 210))
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 850, height: 210),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        window.alphaValue = 0
        window.orderBack(nil)
        defer { window.orderOut(nil) }
        func find(_ view: NSView) -> DraftTextView? {
            if let editor = view as? DraftTextView { return editor }
            return view.subviews.compactMap(find).first
        }
        host.layoutSubtreeIfNeeded()
        let editor = try XCTUnwrap(find(host))
        XCTAssertTrue(window.makeFirstResponder(editor))
        for chunk in ["H", "ello", String(repeating: " wrapped text", count: 38), "\nMore"] {
            editor.insertText(chunk, replacementRange: editor.selectedRange())
            try await Task.sleep(for: .milliseconds(90))
            host.layoutSubtreeIfNeeded()
            XCTAssertEqual(editor.string, draft.text)
            XCTAssertTrue(window.firstResponder === editor)
            let selection = editor.selectedRange()
            XCTAssertEqual(selection.location, (draft.text as NSString).length)
            let manager = try XCTUnwrap(editor.layoutManager)
            let container = try XCTUnwrap(editor.textContainer)
            manager.ensureLayout(for: container)
            let glyph = manager.glyphIndexForCharacter(at: selection.location - 1)
            let bounds = manager.boundingRect(forGlyphRange: NSRange(location: glyph, length: 1), in: container)
            let caret = bounds.offsetBy(dx: editor.textContainerOrigin.x, dy: editor.textContainerOrigin.y)
            XCTAssertTrue(editor.visibleRect.insetBy(dx: -2, dy: -2).contains(CGPoint(x: caret.midX, y: caret.midY)),
                          "Caret \(caret) outside visible area \(editor.visibleRect) after typing")
        }
    }

    func testStoppedTurnOnlyShowsActualConversationText() {
        for reply in ["", "Partial answer"] {
            let turn = SavedTurn(turn_id: "turn", text: "Question", reply: reply, state: "interrupted", attachments: nil)
            XCTAssertEqual(turn.messages.map(\.text), ["Question", reply].filter { !$0.isEmpty })
        }
    }

    func testStandaloneWakeAndRevisionsReachNativeComposer() async throws {
        _ = NSApplication.shared
        let draft = VoiceTestDraft()
        let binding = Binding(get: { draft.text }, set: { draft.text = $0 })
        let composer = DesktopComposer(draft: binding, pointSize: 16, action: .send(true),
                                       accent: .accentColor, send: {}, stop: {})
        let host = NSHostingView(rootView: composer.frame(width: 720))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        func field(in view: NSView) -> DraftTextView? {
            if let editor = view as? DraftTextView { return editor }
            for child in view.subviews { if let editor = field(in: child) { return editor } }
            return nil
        }
        let editor = try XCTUnwrap(field(in: host))
        var utterance = WakeUtterance()
        draft.text = try XCTUnwrap(utterance.updateDraft(with: "Hey Trustee", current: draft.text))
        XCTAssertEqual(draft.text, "")
        // Apple may replace the standalone wake hypothesis with just the question.
        for hypothesis in ["What", "What time", "What time is it?"] {
            draft.text = try XCTUnwrap(utterance.updateDraft(with: hypothesis, current: draft.text))
            for _ in 0..<50 where editor.string != hypothesis {
                try await Task.sleep(for: .milliseconds(10))
                host.layoutSubtreeIfNeeded()
            }
            XCTAssertEqual(editor.string, hypothesis)
        }
    }

    func testShiftReturnEditsSelectionAndReturnSubmitsEntireDraft() throws {
        _ = NSApplication.shared
        let editor = DraftTextView()
        editor.isRichText = false
        editor.string = "first line, second line"
        editor.setSelectedRange(NSRange(location: 10, length: 2))
        var sent: [String] = []
        editor.submit = { sent.append(editor.string) }
        func enter(_ modifiers: NSEvent.ModifierFlags) throws {
            let event = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                timestamp: 0, windowNumber: 0, context: nil, characters: "\r",
                charactersIgnoringModifiers: "\r", isARepeat: false, keyCode: 36))
            editor.keyDown(with: event)
        }
        try enter(.shift)
        XCTAssertTrue(sent.isEmpty)
        XCTAssertEqual(editor.string, "first line\nsecond line")
        try enter([])
        XCTAssertEqual(sent, ["first line\nsecond line"])
    }

    func testEditorPastesMultipleFinderFilesBeforeTheirTextRepresentations() throws {
        _ = NSApplication.shared
        let directory = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let names = ["Meeting notes.txt", "Second file.csv"]
        let items = try names.map { name in
            let url = directory.appending(path: name)
            try Data(name.utf8).write(to: url)
            let item = NSPasteboardItem()
            item.setString(name, forType: .string)
            item.setString(url.absoluteString, forType: .fileURL)
            return item
        }
        XCTAssertTrue(board.writeObjects(items))
        let editor = DraftTextView()
        editor.isRichText = false
        editor.string = "Keep my text"
        var received: [DesktopAttachmentSource] = []
        editor.importItems = { received = $0 }
        XCTAssertTrue(editor.readSelection(from: board))
        let files = try received.map { try $0.load() }
        XCTAssertEqual(files.map(\.name), names)
        XCTAssertEqual(files.map(\.data), names.map { Data($0.utf8) })
        XCTAssertEqual(editor.string, "Keep my text")
        board.clearContents()
        board.setString(" new draft", forType: .string)
        editor.setSelectedRange(NSRange(location: editor.string.utf16.count, length: 0))
        XCTAssertTrue(editor.readSelection(from: board))
        XCTAssertEqual(editor.string, "Keep my text new draft")
    }

    func testScreenshotPasteAndCopyRoundTrip() throws {
        _ = NSApplication.shared
        let bitmap = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 5, pixelsHigh: 4,
            bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
            bytesPerRow: 0, bitsPerPixel: 0))
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        board.setData(try XCTUnwrap(bitmap.tiffRepresentation), forType: .tiff)
        let editor = DraftTextView()
        var received: [DesktopAttachmentSource] = []
        editor.importItems = { received = $0 }
        XCTAssertTrue(editor.readSelection(from: board))
        let image = try XCTUnwrap(received.first).load()
        XCTAssertEqual(image.name, "")
        XCTAssertEqual(image.uploadName, "image.png")
        XCTAssertEqual(NSBitmapImageRep(data: image.data)?.pixelsWide, 5)
        let url = try DesktopAttachmentExport.file(for: image)
        defer { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }
        DesktopAttachmentExport.copy(image, file: url, to: board)
        XCTAssertEqual(board.data(forType: .png), image.data)
        let copied = try XCTUnwrap(DesktopAttachmentSource.items(from: board).first).load()
        XCTAssertEqual(copied.name, image.uploadName)
        XCTAssertEqual(copied.data, image.data)
    }

    func testRawPDFOnPasteboardAndDroppedProviderKeepsName() async throws {
        _ = NSApplication.shared
        let data = Data("%PDF-1.7\nfixture".utf8)
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        board.setData(data, forType: .pdf)
        let editor = DraftTextView()
        var received: [DesktopAttachmentSource] = []
        editor.importItems = { received = $0 }
        XCTAssertTrue(editor.readSelection(from: board))
        let pasted = try XCTUnwrap(received.first).load()
        XCTAssertEqual(pasted.uploadName, "attachment.pdf")
        XCTAssertEqual(pasted.label, "PDF attachment")
        XCTAssertEqual(pasted.data, data)
        let provider = NSItemProvider()
        provider.suggestedName = "Quarterly review.pdf"
        provider.registerDataRepresentation(for: .pdf, visibility: .all) { completion in
            completion(data, nil)
            return nil
        }
        let dropped = try await DesktopAttachmentSource.loadDrop(provider)
        XCTAssertEqual(dropped.name, "Quarterly review.pdf")
        XCTAssertEqual(dropped.data, data)
    }

    func testFileDropProviderLoadsBytesAndLargeFilesAreRejected() async throws {
        let file = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString + ".pdf")
        defer { try? FileManager.default.removeItem(at: file) }
        try Data("document".utf8).write(to: file)
        let provider = NSItemProvider(object: file as NSURL)
        let dropped = try await DesktopAttachmentSource.loadDrop(provider)
        XCTAssertEqual(dropped.name, file.lastPathComponent)
        XCTAssertEqual(dropped.data, Data("document".utf8))
        let handle = try FileHandle(forWritingTo: file)
        try handle.truncate(atOffset: UInt64(DraftAttachment.maxBytes + 1))
        try handle.close()
        XCTAssertThrowsError(try DesktopAttachmentSource.file(file).load())
    }

    func testManualMicKeepsFinalRevisionOnceWhenClickedAgain() {
        var kept: [String] = []
        let mic = DesktopDictation()
        mic.beginMessage { kept.append($0) }
        mic.receiveManual("change", final: false)
        mic.receiveManual("change the time", final: false)
        XCTAssertTrue(kept.isEmpty)
        mic.toggle { _ in XCTFail("A second click should finish the current turn") }
        mic.receiveManual("Change the time.", final: true)
        mic.receiveManual("late result", final: true)
        XCTAssertEqual(kept, ["Change the time."])
        XCTAssertFalse(mic.active)
    }

    func testEscapeCancelsVoiceMessageAndPreservesSelectedText() throws {
        let editor = DraftTextView()
        editor.string = "Keep the original"
        let selection = (editor.string as NSString).range(of: "original")
        editor.setSelectedRange(selection)
        let microphone = DesktopDictation()
        microphone.beginMessage { _ in XCTFail("Cancelled speech must not send") }
        editor.escape = { microphone.cancel(); return true }
        microphone.receiveManual("replacement", final: false)
        let escape = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
            timestamp: 0, windowNumber: 0, context: nil, characters: "\u{1b}",
            charactersIgnoringModifiers: "\u{1b}", isARepeat: false, keyCode: 53))
        editor.keyDown(with: escape)
        microphone.receiveManual("late result", final: true)
        XCTAssertFalse(microphone.active)
        XCTAssertEqual(editor.string, "Keep the original")
        XCTAssertEqual(editor.selectedRange(), selection)
    }

    func testComposerActionTracksOneTurn() {
        var actions: [String] = []
        let states: [(ReplyPhase?, Bool, ComposerAction)] = [
            (nil, false, .send(true)), (.sending, false, .stop(false)), (.waiting, false, .stop(true)),
            (.receiving, false, .stop(true)), (.receiving, true, .stop(false)), (nil, false, .send(true))
        ]
        for (phase, stopping, expected) in states {
            let action = ComposerAction(phase: phase, stopping: stopping, canSend: true)
            XCTAssertEqual(action, expected)
            XCTAssertEqual(action.symbol, phase == nil ? "arrow.up" : "stop.fill")
            action.perform(send: { actions.append("send") }, stop: { actions.append("stop") })
        }
        XCTAssertEqual(actions, ["send", "stop", "stop", "send"])
    }

    func testReplyRetainsParagraphBreaksAndInlineEmphasis() {
        let reply = DesktopReply.formatted("**First point**\n\nThen `code`.")
        XCTAssertEqual(String(reply.characters), "First point\n\nThen code.")
        XCTAssertTrue(reply.runs.contains { $0.inlinePresentationIntent?.contains(.stronglyEmphasized) == true })
        XCTAssertTrue(reply.runs.contains { $0.inlinePresentationIntent?.contains(.code) == true })
    }

    func testReferenceDefaultsAndSingleLineComposer() {
        _ = NSApplication.shared
        XCTAssertEqual(DesktopText.native(size: 17).fontName, "IBMPlexSans-Regular")
        XCTAssertEqual(DesktopText.pointSize(step: 0), 15.3, accuracy: 0.001)
        XCTAssertEqual(DesktopText.pointSize(step: 1), 15.3 * 1.12, accuracy: 0.001)
        XCTAssertEqual(DesktopText.pointSize(step: 0, base: 16), 16)
        let composer = DesktopComposer(draft: .constant(""), pointSize: 16, action: .send(false),
                                      accent: Foundry.accent, send: {}, stop: {})
        let host = NSHostingView(rootView: composer.frame(width: 720))
        host.layoutSubtreeIfNeeded()
        XCTAssertEqual(host.fittingSize.height, 48, accuracy: 1)
    }

    func testComposerGrowsThenCapsAtSixLines() {
        _ = NSApplication.shared
        func height(_ draft: String) -> CGFloat {
            let composer = DesktopComposer(draft: .constant(draft), pointSize: 15, action: .send(true),
                                           accent: .accentColor, send: {}, stop: {})
            let host = NSHostingView(rootView: composer.frame(width: 430))
            host.layoutSubtreeIfNeeded()
            return host.fittingSize.height
        }
        let short = height("One line")
        let medium = height("One\nTwo\nThree")
        let six = height(Array(repeating: "Line", count: 6).joined(separator: "\n"))
        let long = height(Array(repeating: "Line", count: 12).joined(separator: "\n"))
        XCTAssertGreaterThan(medium, short + 10)
        XCTAssertGreaterThan(six, medium + 10)
        XCTAssertEqual(long, six, accuracy: 1)
    }
}
