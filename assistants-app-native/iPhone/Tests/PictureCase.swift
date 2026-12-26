import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Draws a view in a real window and keeps the picture, for the tests whose look is judged by eye.
/// What: each picture has a strip that says "Simulator". `TA_SETTINGS_PICTURES` names a folder for PNG files; they are
/// always attached to the test. One flat colour is a failure.
/// Test: `PhoneSettingsPictureTests`, `PhoneOKGPictureTests`.
@MainActor class PictureCase: XCTestCase {
    struct Look { let name: String; let style: UIUserInterfaceStyle; let size: DynamicTypeSize }
    struct Place { let name: String; let size: CGSize; var narrow = false }
    static let looks = [Look(name: "light", style: .light, size: .large), Look(name: "dark", style: .dark, size: .large),
                                Look(name: "largest", style: .light, size: .accessibility5)]
    static var isPad: Bool { UIDevice.current.userInterfaceIdiom == .pad }
    static let device = isPad ? "ipad" : "iphone"
    static let places = isPad
        ? [Place(name: "portrait", size: CGSize(width: 820, height: 1180)), Place(name: "landscape", size: CGSize(width: 1180, height: 820)),
           Place(name: "split", size: CGSize(width: 320, height: 1180), narrow: true)]
        : [Place(name: "portrait", size: CGSize(width: 402, height: 874)), Place(name: "small", size: CGSize(width: 320, height: 568))]

    var window: UIWindow?

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    func show(_ view: some View, _ place: Place, _ look: Look) async throws -> UIViewController {
        window?.isHidden = true
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let made = UIWindow(windowScene: scene)
        made.frame = CGRect(origin: .zero, size: place.size)
        made.overrideUserInterfaceStyle = look.style
        if place.narrow { made.traitOverrides.horizontalSizeClass = .compact }
        let host = UIHostingController(rootView: view.dynamicTypeSize(look.size)
            .foregroundStyle(Foundry.text).background(Foundry.canvas).tint(Foundry.accent))
        made.rootViewController = host
        made.makeKeyAndVisible()
        made.frame = CGRect(origin: .zero, size: place.size)
        window = made
        try await Task.sleep(for: .milliseconds(1200))
        return host
    }

    func save(_ name: String) throws {
        let window = try XCTUnwrap(window)
        let strip: CGFloat = 24
        let size = CGSize(width: window.bounds.width, height: window.bounds.height + strip)
        let format = UIGraphicsImageRendererFormat()
        format.scale = 2
        let image = UIGraphicsImageRenderer(size: size, format: format).image { context in
            UIColor.white.setFill()
            context.fill(CGRect(origin: .zero, size: size))
            ("Simulator, " + name as NSString).draw(at: CGPoint(x: 8, y: 4), withAttributes: [
                .font: UIFont.systemFont(ofSize: 13, weight: .semibold), .foregroundColor: UIColor.red])
            XCTAssertTrue(window.drawHierarchy(in: CGRect(origin: CGPoint(x: 0, y: strip), size: window.bounds.size), afterScreenUpdates: true))
        }
        let full = Self.device + "-" + name
        XCTAssertGreaterThan(try shades(image, below: strip), 8, full + " is empty")
        let attachment = XCTAttachment(image: image)
        attachment.name = full
        attachment.lifetime = .keepAlways
        add(attachment)
        guard let path = ProcessInfo.processInfo.environment["TA_SETTINGS_PICTURES"] else { return }
        try XCTUnwrap(image.pngData()).write(to: URL(filePath: path).appending(path: full + ".png"))
    }

    /// Different brightness values on a small copy of the picture, without the strip.
    func shades(_ image: UIImage, below strip: CGFloat) throws -> Int {
        let side = 200
        let context = try XCTUnwrap(CGContext(data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: side,
                                              space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue))
        context.interpolationQuality = .none
        let whole = try XCTUnwrap(image.cgImage)
        let top = Int(strip * image.scale)
        let shown = try XCTUnwrap(whole.cropping(to: CGRect(x: 0, y: top, width: whole.width, height: whole.height - top)))
        context.draw(shown, in: CGRect(x: 0, y: 0, width: side, height: side))
        let bytes = try XCTUnwrap(context.data).assumingMemoryBound(to: UInt8.self)
        return Set(UnsafeBufferPointer(start: bytes, count: side * side)).count
    }
}
