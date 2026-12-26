import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Why: the gear, the avatar and the settings are judged from pictures (#14212).
/// What: draws the real shell and settings with a stub Mac and invented names. Each picture has a strip that says
/// "Simulator". `TA_SETTINGS_PICTURES` names a folder for PNG files; they are always attached to the test.
/// Test: this file fails when a sheet does not open or a picture is one flat colour. It does not judge the look.
@MainActor final class PhoneSettingsPictureTests: PictureCase {
    private let folder = URL.temporaryDirectory.appending(path: "avatar-pictures")

    override func tearDown() async throws {
        try await super.tearDown()
        try? FileManager.default.removeItem(at: folder)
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
        let pages: [(String, PhoneSettings.Page)] = [("picture", .picture), ("profile", .profile), ("signins", .signIns("sample"))]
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
