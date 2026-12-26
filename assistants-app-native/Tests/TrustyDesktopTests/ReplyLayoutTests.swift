import SwiftUI
import XCTest
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// A view in a real window, as tall as it needs at `width`. `ImageRenderer` leaves a scroll view empty; a window does not.
@MainActor final class ReplyWindow {
    #if os(iOS)
    private let window: UIWindow
    private let page: UIView
    /// iOS draws no window of about 12000 pixels, so a taller page moves past a lower window.
    private static let highest: CGFloat = 1200

    init(_ view: some View, width: CGFloat, dark: Bool = false) throws {
        let host = UIHostingController(rootView: view.ignoresSafeArea())
        host.safeAreaRegions = []
        page = host.view
        let height = host.sizeThatFits(in: CGSize(width: width, height: .greatestFiniteMagnitude)).height.rounded(.up)
        window = UIWindow(windowScene: try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene))
        window.overrideUserInterfaceStyle = dark ? .dark : .light
        let root = UIViewController()
        root.addChild(host)
        root.view.addSubview(page)
        host.didMove(toParent: root)
        window.rootViewController = root
        window.makeKeyAndVisible()
        window.frame = CGRect(x: 0, y: 0, width: width, height: min(height, Self.highest))
        page.frame = CGRect(x: 0, y: 0, width: width, height: height)
        window.layoutIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.4))
    }

    func close() { window.isHidden = true }

    func image() throws -> CGImage {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 2
        let image = UIGraphicsImageRenderer(size: page.bounds.size, format: format).image { _ in
            for top in stride(from: 0, to: page.bounds.height, by: Self.highest) {
                page.frame.origin.y = -top
                RunLoop.main.run(until: Date().addingTimeInterval(0.1))
                XCTAssertTrue(window.drawHierarchy(in: window.bounds.offsetBy(dx: 0, dy: top), afterScreenUpdates: true))
            }
        }
        page.frame.origin.y = 0
        return try XCTUnwrap(image.cgImage)
    }
    #else
    private let window: NSWindow
    private let host: NSView

    init(_ view: some View, width: CGFloat, dark: Bool = false) throws {
        _ = NSApplication.shared
        let host = NSHostingView(rootView: view.frame(width: width).fixedSize(horizontal: false, vertical: true))
        self.host = host
        window = NSWindow(contentRect: CGRect(origin: .zero, size: CGSize(width: width, height: host.fittingSize.height.rounded(.up))),
                          styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        window.contentView = host
        window.orderBack(nil)
        host.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.4))
    }

    func close() { window.close() }

    func image() throws -> CGImage {
        let bitmap = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: bitmap)
        return try XCTUnwrap(bitmap.cgImage)
    }
    #endif
}

extension CGImage {
    /// The fewest different grey values in any part of 800 pixel rows. A part that was not drawn has one.
    @MainActor func fewestShades() throws -> Int {
        let parts = max(1, height / 800), side = 200
        return try (0..<parts).map { part in
            let shown = try XCTUnwrap(cropping(to: CGRect(x: 0, y: part * height / parts, width: width, height: height / parts)))
            let context = try XCTUnwrap(CGContext(data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: side,
                                                  space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue))
            context.interpolationQuality = .none
            context.draw(shown, in: CGRect(x: 0, y: 0, width: side, height: side))
            let bytes = try XCTUnwrap(context.data).assumingMemoryBound(to: UInt8.self)
            return Set(UnsafeBufferPointer(start: bytes, count: side * side)).count
        }.min() ?? 0
    }
}

/// Why: a nested item ended in "…" and a second paragraph was missing (#14390), while the measured height was right.
/// What: reads how SwiftUI laid out each text of the real view, in a window and in a picture, at several widths and sizes.
/// Test: this file.
@available(macOS 15, iOS 18, *)
@MainActor final class ReplyLayoutTests: XCTestCase {
    private struct Line { let x: CGFloat; let right: CGFloat; let lines: Int; let glyphs: Int; let cut: Bool }
    @MainActor private final class Found { var texts: [Line] = [] }

    private static let long = "the small ones go to the bench where the wind does not reach them and the afternoon light is weaker than at the wall"
    private static let widths: [CGFloat] = [240, 390, 760]

    private func texts(_ reply: String, width: CGFloat, large: Bool, inWindow: Bool, streaming: Bool = false) throws -> [Line] {
        let found = Found()
        #if os(iOS)
        let page = ReplyTextView(text: reply, streaming: streaming).font(.body).dynamicTypeSize(large ? .accessibility3 : .large)
        #else
        let size = DesktopText.pointSize(step: large ? 6 : 0)
        let page = ReplyTextView(text: reply, streaming: streaming)
            .font(Font(DesktopText.native(size: size))).environment(\.replyTextSize, size)
            .lineSpacing(DesktopText.extraLeading(size: size, multiple: 1.6))
        #endif
        let probe = page.frame(width: width, alignment: .leading).overlayPreferenceValue(Text.LayoutKey.self) { layouts in
            GeometryReader { space in
                let _ = found.texts = layouts.map { item in
                    Line(x: space[item.origin].x,
                         right: space[item.origin].x + (item.layout.map { $0.typographicBounds.rect.maxX }.max() ?? 0), lines: item.layout.count,
                         glyphs: item.layout.reduce(0) { $0 + $1.reduce(0) { $0 + $1.count } }, cut: item.layout.isTruncated)
                }
                Color.clear
            }
        }
        if inWindow {
            try ReplyWindow(probe, width: width).close()
        } else {
            let renderer = ImageRenderer(content: probe)
            renderer.proposedSize = ProposedViewSize(width: width, height: nil)
            _ = try XCTUnwrap(renderer.cgImage)
        }
        XCTAssertFalse(found.texts.isEmpty, "no text was laid out")
        return found.texts
    }

    private func eachSetting(_ check: (_ width: CGFloat, _ large: Bool, _ inWindow: Bool, _ name: String) throws -> Void) throws {
        for width in Self.widths {
            for large in [false, true] {
                for inWindow in [false, true] {
                    try check(width, large, inWindow, "width \(Int(width))\(large ? ", large" : "")\(inWindow ? ", window" : ", picture")")
                }
            }
        }
    }

    func testNoTextOfTheSampleIsCut() throws {
        try eachSetting { width, large, inWindow, name in
            let cut = try texts(ReplyMarkdownSample.text, width: width, large: large, inWindow: inWindow).filter(\.cut)
            XCTAssertEqual(cut.count, 0, name)
        }
    }

    /// The long text takes as many lines in its place as it takes alone at the width that is left there.
    func testLongTextTakesTheHeightItNeedsInEveryPlace() throws {
        let long = Self.long
        let places: [(name: String, reply: String, alone: String)] = [
            ("item", "- \(long)\n- b", long),
            ("nested", "- a\n  - \(long)\n  - b\n- c", long),
            ("three deep", "- a\n  - b\n    - \(long)\n    - c\n  - d\n- e", long),
            ("number", "9. a\n10. \(long)\n11. b", long),
            ("paragraphs", "- a\n- b\n\n  \(long)\n- c", "b\n\n" + long),
            ("nested paragraphs", "- a\n  - b\n\n    \(long)\n  - c", "b\n\n" + long),
            ("quote", "> \(long)\n>\n> - a\n>   - b", long),
            ("list in a quote", "> a\n>\n> - b\n>   - \(long)\n>   - c", long),
        ]
        try eachSetting { width, large, inWindow, setting in
            for place in places {
                let name = place.name + ", " + setting
                let all = try texts(place.reply, width: width, large: large, inWindow: inWindow)
                XCTAssertFalse(all.contains(where: \.cut), name)
                let text = try XCTUnwrap(all.max { $0.glyphs < $1.glyphs })
                let alone = try XCTUnwrap(texts(place.alone, width: width - text.x, large: large, inWindow: inWindow).first)
                XCTAssertGreaterThan(alone.lines, 1, name)
                XCTAssertEqual(text.lines, alone.lines, name)
                XCTAssertEqual(text.glyphs, alone.glyphs, name)
            }
        }
    }

    func testCodeTableCellsAndMarksAreNotCut() throws {
        let long = Self.long
        try eachSetting { width, large, inWindow, name in
            for reply in ["- a\n  - b\n\n    ```sh\n    \(long)\n    ```\n  - c", "| a | b |\n|---|---|\n| c | \(long) |\n| d | e |",
                          "- a\n  - b\n\n    | c |\n    |---|\n    | \(long) |\n  - d", "1. a\n2) b\n3. c", "- a\n• b\n* c"] {
                // Only a window lays out a table that scrolls.
                if !inWindow, reply.contains("|---|") { continue }
                XCTAssertFalse(try texts(reply, width: width, large: large, inWindow: inWindow).contains(where: \.cut), name + ": " + reply.prefix(12))
            }
        }
    }

    func testALongWordStaysInsideTheWidth() throws {
        let word = String(repeating: "garden", count: 34).prefix(200)
        try eachSetting { width, large, inWindow, name in
            for reply in ["\(word)", "- a\n  - \(word)\n  - b", "> \(word)"] {
                let all = try texts(reply, width: width, large: large, inWindow: inWindow)
                XCTAssertFalse(all.contains(where: \.cut), name)
                XCTAssertLessThanOrEqual(try XCTUnwrap(all.map(\.right).max()), width + 1, name)
            }
        }
    }

    func testANestedListIsNotCutWhileItArrives() throws {
        let reply = "- a\n  - \(Self.long)\n  - \(Self.long)"
        try eachSetting { width, large, inWindow, name in
            let all = try texts(reply, width: width, large: large, inWindow: inWindow, streaming: true)
            XCTAssertFalse(all.contains(where: \.cut), name)
            XCTAssertEqual(all.filter { $0.lines > 1 }.count, 2, name)
        }
    }

    /// Prints the times and checks none: they depend on the load of the computer.
    func testPrintTheTimeOfALongList() {
        let list = (1...300).map { "\($0). Water bed \($0) and look at the leaves of each plant before the sun reaches the wall." }.joined(separator: "\n")
        let size = CGSize(width: 390, height: CGFloat.greatestFiniteMagnitude)
        for streaming in [false, true] {
            func page(_ text: String) -> some View { ReplyTextView(text: text, streaming: streaming).frame(width: size.width) }
            #if os(iOS)
            let host = UIHostingController(rootView: page(list))
            func layOut() { _ = host.sizeThatFits(in: size) }
            #else
            let host = NSHostingView(rootView: page(list))
            func layOut() { _ = host.fittingSize }
            #endif
            let first = ContinuousClock().measure { layOut() }
            let next = ContinuousClock().measure {
                host.rootView = page(list + " And")
                layOut()
            }
            print("REPLY TIME 300 items, \(streaming ? "streaming" : "finished"): first layout \(first), one more word \(next)")
        }
    }

    /// Without a scroll view's content the picture of a wide table is one flat colour.
    func testAWideTableIsDrawnInAWindow() throws {
        let wide = "| " + Self.long + " | " + Self.long + " |\n|---|---|\n| a | b |"
        let window = try ReplyWindow(ReplyTextView(text: wide, streaming: false).padding(20).background(Foundry.canvas), width: 240)
        defer { window.close() }
        let image = try window.image()
        let side = 240
        let context = try XCTUnwrap(CGContext(data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: side,
                                              space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue))
        context.interpolationQuality = .none
        context.draw(image, in: CGRect(x: 0, y: 0, width: side, height: side))
        let bytes = try XCTUnwrap(context.data).assumingMemoryBound(to: UInt8.self)
        let dark = UnsafeBufferPointer(start: bytes, count: side * side).filter { $0 < 110 }.count
        XCTAssertGreaterThan(dark, 200)
    }
}
