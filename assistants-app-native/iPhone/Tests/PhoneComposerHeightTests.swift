import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Where the parts of the box are, in the window that the keyboard leaves free.
@MainActor private final class Places { var frames: [String: CGRect] = [:] }

private extension View {
    func watched(_ name: String, _ places: Places) -> some View {
        onGeometryChange(for: CGRect.self) { $0.frame(in: .named("free")) } action: { places.frames[name] = $0 }
    }
}

/// The real layouts and the real text view, with plain stand-ins for the buttons and files, in one of the shapes a device has.
private struct Box: View {
    let text: String
    let files: Bool
    let places: Places
    var body: some View {
        ComposerStage(expanded: true, fits: true, restingWidth: { $0 - 28 }) {
            Color.clear
            ComposerScrim(shown: true) {}
            ComposerColumn(expanded: true) {
                ComposerHeader(title: "Message sample") {}.layoutValue(key: ComposerColumn.Part.self, value: .header)
                if files {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 4) {
                            Color.blue.frame(width: 120, height: 50).watched("files", places)
                            Text("Files stay in this conversation. The assistant receives your text and files.").font(.caption)
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }.layoutValue(key: ComposerColumn.Part.self, value: .notes)
                }
                ComposerRow(expanded: true, spacing: 4, fits: true) {
                    Color.green.frame(width: 36, height: 44).watched("attach", places)
                    PhoneDraftEditor(text: .constant(text), editing: .constant(false), fills: true) { _ in }
                        .watched("text", places).padding(.vertical, 12).padding(.horizontal, 8)
                    Color.red.frame(width: 140, height: 44).watched("send", places)
                }.padding(5)
            }.padding(EdgeInsets(top: 4, leading: 6, bottom: 6, trailing: 6)).frame(maxHeight: .infinity).watched("box", places)
        }.coordinateSpace(.named("free"))
    }
}

/// Why: the opened editor of the iPhone and iPad is as small as its text allows, and Send and the files never leave the screen.
/// What: the heights of the real layouts in the free space of the devices, and how `ComposerColumn` shares too little height.
/// Test: this file. `PhoneComposerEditorTests` opens the real chat.
@MainActor final class PhoneComposerHeightTests: XCTestCase {
    private var window: UIWindow?
    private let phone = CGSize(width: 402, height: 780)

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    private func places(_ free: CGSize, text: String = "", files: Bool = false, size: DynamicTypeSize = .large) async throws -> [String: CGRect] {
        let places = Places()
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let made = UIWindow(windowScene: scene)
        made.rootViewController = UIHostingController(rootView: Box(text: text, files: files, places: places)
            .frame(width: free.width, height: free.height).dynamicTypeSize(size).ignoresSafeArea())
        window?.isHidden = true
        made.makeKeyAndVisible()
        window = made
        try await Task.sleep(for: .milliseconds(400))
        return places.frames
    }

    private func lines(_ count: Int) -> String { (1...count).map { "Line \($0)" }.joined(separator: "\n") }
    private let line = UIFont.systemFont(ofSize: 17).lineHeight

    func testAnEmptyEditorShowsThreeToFourLinesAndItsButtonsAndNoMore() async throws {
        for free in [phone, CGSize(width: 375, height: 647), CGSize(width: 1180, height: 796)] {
            let found = try await places(free)
            let text = try XCTUnwrap(found["text"]), box = try XCTUnwrap(found["box"]), send = try XCTUnwrap(found["send"])
            XCTAssertGreaterThanOrEqual(text.height, line * 3 - 1, "\(free)")
            XCTAssertLessThanOrEqual(text.height, line * 4 + 1, "\(free)")
            XCTAssertGreaterThanOrEqual(send.minY, text.maxY, "the buttons stand under the text")
            // Header 44, buttons 44, the text, and 53 points of space between and around them.
            XCTAssertLessThanOrEqual(box.height, text.height + 44 + 44 + 54, "\(free)")
            XCTAssertEqual(box.midY, free.height / 2, accuracy: 1)
        }
    }

    func testTheEditorGrowsLineByLineToTheOldSizeAndNoFurther() async throws {
        var heights: [CGFloat] = []
        for count in 3...7 {
            let found = try await places(phone, text: lines(count))
            heights.append(try XCTUnwrap(found["text"]).height)
        }
        for (one, next) in zip(heights, heights.dropFirst()) { XCTAssertEqual(next - one, line, accuracy: 1.5) }
        // The stage keeps the resting height it saw last; this one is opened at once, so 64 points.
        let most = ComposerStage.openSize(resting: CGSize(width: phone.width - 28, height: 64), window: phone).height
        XCTAssertEqual(most, 429, accuracy: 0.1, "55 percent of the height, as before")
        for count in [80, 160] {
            let found = try await places(phone, text: lines(count))
            XCTAssertEqual(try XCTUnwrap(found["box"]).height, most, accuracy: 1, "\(count)")
        }
    }

    /// The free height is the screen without its bars and the keyboard.
    func testSendAndTheFilesStayOnTheScreenInEveryShape() async throws {
        let shapes: [(String, CGSize)] = [("SE", CGSize(width: 375, height: 387)), ("SE on its side", CGSize(width: 667, height: 175)),
                                          ("large", CGSize(width: 440, height: 560)), ("large on its side", CGSize(width: 832, height: 200)),
                                          ("iPad", CGSize(width: 820, height: 760)), ("iPad on its side", CGSize(width: 1180, height: 380))]
        for (name, free) in shapes {
            for size in [DynamicTypeSize.large, .accessibility5] {
                for text in ["", lines(40)] {
                    let found = try await places(free, text: text, files: true, size: size), what = "\(name), \(size), \(text.count) letters"
                    let screen = CGRect(origin: .zero, size: free).insetBy(dx: -0.5, dy: -0.5)
                    let files = try XCTUnwrap(found["files"]), field = try XCTUnwrap(found["text"])
                    for part in ["send", "attach"] {
                        let frame = try XCTUnwrap(found[part])
                        XCTAssertTrue(screen.contains(frame), "\(part) \(frame) in \(what)")
                        // At the largest text on a phone on its side up to three points of the files are cut.
                        XCTAssertGreaterThanOrEqual(min(frame.minY, field.minY), files.maxY - 3, "\(part) does not cover the files, \(what)")
                    }
                    XCTAssertTrue(screen.contains(files), what)
                    XCTAssertTrue(screen.contains(field), "\(field) in \(what)")
                    XCTAssertGreaterThan(field.height, 19, what)
                    XCTAssertGreaterThan(field.width, 60, what)
                }
            }
        }
    }

    func testTheRowIsOneLineOnlyWhereTwoDoNotFit() async throws {
        let flat = try await places(CGSize(width: 667, height: 175), files: true), high = try await places(phone, files: true)
        XCTAssertEqual(try XCTUnwrap(flat["send"]).midY, try XCTUnwrap(flat["text"]).midY, accuracy: 20)
        XCTAssertLessThan(try XCTUnwrap(flat["text"]).maxX, try XCTUnwrap(flat["send"]).minX)
        XCTAssertGreaterThan(try XCTUnwrap(high["send"]).minY, try XCTUnwrap(high["text"]).maxY)
    }

    func testTheHeightIsSharedInTheRightOrder() {
        func share(_ total: CGFloat, notes: CGFloat = 90, row: CGFloat = 143) -> ComposerColumn.Heights {
            ComposerColumn.share(total, header: 44, notes: notes, row: row, least: 54)
        }
        XCTAssertEqual(share(285), .init(notes: 90, row: 143), "enough for all")
        XCTAssertEqual(share(400, row: 2000), .init(notes: 90, row: 258), "a long text takes the rest")
        XCTAssertEqual(share(200), .init(notes: 50, row: 98), "the notes scroll, the files stay")
        XCTAssertEqual(share(149), .init(beside: true, notes: 90, row: 55), "the X goes beside the notes")
        XCTAssertEqual(share(99, notes: 0), .init(beside: true, notes: 41, row: 54))
    }

    /// The box at rest is laid out as the stack that it was.
    func testTheColumnAtRestIsAPlainStack() {
        @ViewBuilder func notes() -> some View {
            Color.blue.frame(width: 120, height: 50)
            Text("Files stay in this conversation. The assistant receives your text and files.").font(.caption)
        }
        let row = Color.red.frame(height: 66)
        let now = ComposerColumn(expanded: false) {
            ScrollView { VStack(alignment: .leading, spacing: 4) { notes() }.frame(maxWidth: .infinity, alignment: .leading) }
                .layoutValue(key: ComposerColumn.Part.self, value: .notes)
            row
        }
        let before = VStack(alignment: .leading, spacing: 4) { notes(); row }
        let bare = ComposerColumn(expanded: false) { row }
        let room = CGSize(width: 320, height: 10_000)
        let height = UIHostingController(rootView: before.fixedSize(horizontal: false, vertical: true)).sizeThatFits(in: room).height
        XCTAssertEqual(UIHostingController(rootView: now.fixedSize(horizontal: false, vertical: true)).sizeThatFits(in: room).height, height, accuracy: 0.5)
        XCTAssertEqual(UIHostingController(rootView: bare.fixedSize(horizontal: false, vertical: true)).sizeThatFits(in: room).height, 66, accuracy: 0.5)
    }
}
