import SwiftUI
import UniformTypeIdentifiers
import XCTest
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// Attachments need no name and show none (#14329); runs in the Mac and the iPhone suite.
@MainActor final class AttachmentMarkTests: XCTestCase {
    private func pixels(_ view: some View) throws -> Data {
        let image = try XCTUnwrap(ImageRenderer(content: view.frame(width: 300, height: 80).background(.white)).cgImage)
        return try XCTUnwrap(image.dataProvider?.data as Data?)
    }

    /// The same picture for two names of one kind: the name is not drawn. Another kind changes it.
    private func assertNoVisibleName(_ view: (String) -> AnyView, line: UInt = #line) throws {
        let short = try pixels(view("a.pdf"))
        XCTAssertEqual(short, try pixels(view("Quite another sample name.pdf")), line: line)
        XCTAssertNotEqual(short, try pixels(view("a.txt")), "the kind shows", line: line)
    }

    func testTheComposerShowsNoName() throws {
        try assertNoVisibleName { name in
            let item = DraftAttachment(name: name, data: Data([1]))
            #if os(iOS)
            return AnyView(PhoneAttachmentPreview(attachment: item) {})
            #else
            return AnyView(DesktopAttachmentChip(item: item, remove: {}, report: { _ in }))
            #endif
        }
    }

    func testASentMessageShowsNoNameAlsoWhenReloaded() throws {
        try assertNoVisibleName { AnyView(AttachmentMarks(names: [$0])) }
        #if os(iOS)
        try assertNoVisibleName { name in
            let json = #"{"turn_id":"1","text":"Read this","reply":"","attachments":[{"id":"a","name":"\#(name)","size":5}]}"#
            let turn = try! JSONDecoder().decode(SavedTurn.self, from: Data(json.utf8))
            return AnyView(PhoneMessage(message: turn.messages[0], streaming: false, canBranch: false, branch: {}))
        }
        #endif
    }

    func testVoiceOverReadsTheNameOrTheKind() {
        XCTAssertEqual(AttachmentKind.label(name: "Plan.pdf"), "Plan.pdf")
        for (name, type, label) in [("", UTType.jpeg, "Image attachment"), ("image.jpg", nil, "Image attachment"),
                                    ("attachment.pdf", nil, "PDF attachment"), ("", nil, "File attachment")] as [(String, UTType?, String)] {
            XCTAssertEqual(AttachmentKind.label(name: name, type: type), label)
        }
    }

    func testAnUnnamedOrUnusableNameGetsAnUploadName() {
        for (name, type, expected) in [("", UTType.jpeg, "image.jpg"), ("", .png, "image.png"), ("", .pdf, "attachment.pdf"),
                                       ("", nil, "attachment"), ("a/b.txt", nil, "attachment.txt"), ("..", nil, "attachment"),
                                       (String(repeating: "x", count: 300) + ".png", nil, "image.png"),
                                       ("Plan.pdf", nil, "Plan.pdf")] as [(String, UTType?, String)] {
            let item = DraftAttachment(name: name, data: Data([1]), type: type)
            XCTAssertEqual(item.uploadName, expected)
            XCTAssertFalse(item.filenameSegment.isEmpty)
        }
    }
}
