import SwiftUI
import XCTest
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// Why: #14390 needs pictures of a reply on each device.
/// What: draws the shared sample light and dark, and at a large text size on iPhone and iPad, saved and still
/// arriving, from a real window. Writes PNGs to `TA_REPLY_PICTURES` or the temporary directory (printed), and attaches them on iOS.
/// Checks what a picture can tell: the two states are the same, and larger text takes more height. `ReplyLayoutTests` checks the text.
@MainActor final class ReplyMarkdownPictureTests: XCTestCase {
    private func image(streaming: Bool, scheme: ColorScheme, large: Bool = false, wide: Bool = false, window: Bool = true) throws -> CGImage {
        #if os(iOS)
        let width: CGFloat = wide ? 1500 : UIDevice.current.userInterfaceIdiom == .pad ? 820 : 390
        let page = PhoneMessage(message: Message(id: "sample", fromUser: false, text: ReplyMarkdownSample.text),
                                streaming: streaming, canBranch: false, branch: {})
            .dynamicTypeSize(large ? .accessibility3 : .large)
        #else
        let width: CGFloat = wide ? 1500 : 760, size = DesktopText.pointSize(step: large ? 6 : 0)
        let page = ReplyTextView(text: ReplyMarkdownSample.text, streaming: streaming)
            .font(Font(DesktopText.native(size: size))).environment(\.replyTextSize, size)
            .lineSpacing(DesktopText.extraLeading(size: size, multiple: 1.6))
        #endif
        let sheet = page.padding(24).frame(width: width)
            .foregroundStyle(Foundry.text).tint(Foundry.accent).background(Foundry.canvas)
        if window {
            let shown = try ReplyWindow(sheet, width: width, dark: scheme == .dark)
            defer { shown.close() }
            return try shown.image()
        }
        let renderer = ImageRenderer(content: sheet.environment(\.colorScheme, scheme))
        renderer.proposedSize = ProposedViewSize(width: width, height: nil)
        renderer.scale = 2
        return try XCTUnwrap(renderer.cgImage)
    }

    private func save(_ image: CGImage, _ name: String) throws {
        #if os(iOS)
        let device = UIDevice.current.userInterfaceIdiom == .pad ? "ipad" : "iphone"
        let png = try XCTUnwrap(UIImage(cgImage: image).pngData())
        let attachment = XCTAttachment(data: png, uniformTypeIdentifier: "public.png")
        attachment.name = "\(device)-\(name)"
        attachment.lifetime = .keepAlways
        add(attachment)
        #else
        let device = "mac"
        let png = try XCTUnwrap(NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]))
        #endif
        let directory = ProcessInfo.processInfo.environment["TA_REPLY_PICTURES"].map { URL(filePath: $0) }
            ?? FileManager.default.temporaryDirectory.appending(path: "ta-reply-markdown")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let file = directory.appending(path: "\(device)-\(name).png")
        try png.write(to: file)
        print("REPLY PICTURE \(file.path())")
    }

    func testPicturesOfTheSampleLightAndDark() throws {
        for (scheme, name) in [(ColorScheme.light, "light"), (.dark, "dark")] {
            let saved = try image(streaming: false, scheme: scheme)
            try save(saved, name)
            let done = try image(streaming: false, scheme: scheme, window: false)
            let arriving = try image(streaming: true, scheme: scheme, window: false)
            XCTAssertEqual(done.dataProvider?.data as Data?, arriving.dataProvider?.data as Data?, name)
            let large = try image(streaming: false, scheme: scheme, large: true)
            try save(large, name + "-large")
            // Here every table fits; in the others the widest one scrolls.
            try save(try image(streaming: false, scheme: scheme, wide: true), name + "-wide")
            // Both pages are equally wide in points; a very tall picture has fewer pixels for each point.
            XCTAssertGreaterThan(Double(large.height) / Double(large.width), Double(saved.height) / Double(saved.width))
        }
    }
}
