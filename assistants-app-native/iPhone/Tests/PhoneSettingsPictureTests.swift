import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Why: the gear, the avatar and the settings are judged from pictures (#14212).
/// What: draws the real shell and settings with a stub Mac and invented names. Each picture has a strip that says
/// "Simulator". `TA_SETTINGS_PICTURES` names a folder for PNG files; they are always attached to the test.
/// Test: this file fails when a sheet does not open or a picture is one flat colour. It does not judge the look.
@MainActor final class PhoneSettingsPictureTests: XCTestCase {
    private struct Look { let name: String; let style: UIUserInterfaceStyle; let size: DynamicTypeSize }
    private struct Place { let name: String; let size: CGSize; var narrow = false }
    private static let looks = [Look(name: "light", style: .light, size: .large), Look(name: "dark", style: .dark, size: .large),
                                Look(name: "largest", style: .light, size: .accessibility5)]
    private static var isPad: Bool { UIDevice.current.userInterfaceIdiom == .pad }
    private static let device = isPad ? "ipad" : "iphone"
    private static let places = isPad
        ? [Place(name: "portrait", size: CGSize(width: 820, height: 1180)), Place(name: "landscape", size: CGSize(width: 1180, height: 820)),
           Place(name: "split", size: CGSize(width: 320, height: 1180), narrow: true)]
        : [Place(name: "portrait", size: CGSize(width: 402, height: 874)), Place(name: "small", size: CGSize(width: 320, height: 568))]

    private var window: UIWindow?
    private let folder = URL.temporaryDirectory.appending(path: "avatar-pictures")

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
        try? FileManager.default.removeItem(at: folder)
    }

    private func show(_ view: some View, _ place: Place, _ look: Look) async throws -> UIViewController {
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

    private func save(_ name: String) throws {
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
    private func shades(_ image: UIImage, below strip: CGFloat) throws -> Int {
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

    /// A drawn face stands in for a photo.
    private func portrait() throws -> AvatarPicture {
        let picture = AvatarPicture(file: folder.appending(path: "avatar.jpg"))
        let image = UIGraphicsImageRenderer(size: CGSize(width: 300, height: 300)).image { context in
            UIColor.systemOrange.setFill()
            context.fill(CGRect(x: 0, y: 0, width: 300, height: 300))
            UIColor.brown.setFill()
            context.cgContext.fillEllipse(in: CGRect(x: 100, y: 60, width: 100, height: 110))
            context.cgContext.fillEllipse(in: CGRect(x: 50, y: 190, width: 200, height: 200))
        }
        try picture.use(try XCTUnwrap(image.pngData()))
        return picture
    }

    /// The chat with the gear, then the settings over it. Light shows the initials, the others the picture.
    func testTheChatAndItsSettings() async throws {
        let photo = try portrait()
        for place in Self.places {
            for look in Self.looks {
                SettingsMac.reset()
                let store = SettingsMac.store(rows: 3)
                let picture = look.name == "light" ? AvatarPicture(file: folder.appending(path: "none.jpg")) : photo
                let voice = PhoneVoiceChat()
                var open: (() -> Void)?
                let host = try await show(WorkspaceShell(store: store, picture: picture, voiceChat: voice, systemSize: look.size, offset: .constant(0), lock: {}) { files, settings in
                    PhoneChat(store: store, assets: files, settings: settings, picture: picture, voiceChat: voice).onAppear { open = settings }
                }, place, look)
                // The stub Mac has no list of threads; its warning does not belong in the picture.
                store.directoryError = nil
                try await Task.sleep(for: .milliseconds(300))
                try save("chat-\(place.name)-\(look.name)")
                try XCTUnwrap(open)()
                try await Task.sleep(for: .milliseconds(1500))
                XCTAssertNotNil(host.presentedViewController)
                try save("settings-\(place.name)-\(look.name)")
                voice.voice.simulateRecognition(["water"], mode: .dictation)
                try await Task.sleep(for: .milliseconds(400))
                try save("microphone-\(place.name)-\(look.name)")
                voice.disconnect()
            }
        }
    }

    func testThePages() async throws {
        let photo = try portrait()
        let pages: [(String, PhoneSettings.Page)] = [("picture", .picture), ("profile", .profile), ("signins", .signIns("sample")),
                                                     ("explorer", .explorer("sample"))]
        for (name, wanted) in pages {
            for look in Self.looks {
                SettingsMac.reset()
                try await page(wanted, photo, look)
                try save("\(name)-\(look.name)")
            }
        }
        SettingsMac.reset(refuses: true)
        try await page(.profile, photo, Self.looks[0])
        try save("profile-refused-light")
    }

    private func page(_ page: PhoneSettings.Page, _ picture: AvatarPicture, _ look: Look) async throws {
        _ = try await show(PhoneSettings(store: SettingsMac.store(), assistant: "sample", picture: picture, systemSize: look.size,
                                         offset: .constant(0), path: [page], lock: {}, close: {}), Self.places[0], look)
    }
}
