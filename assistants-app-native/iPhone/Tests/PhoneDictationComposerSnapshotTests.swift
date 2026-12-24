import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Why: #13703 needs rendered evidence of the composer mid-dictation.
/// What: hosts the real `PhoneDraftEditor` on the composer's display binding in a window, labelled test-render, and writes a PNG.
/// Test: `testTheComposerRendersTheDraftThenTheLiveWordsMidDictation`.
@MainActor final class PhoneDictationComposerSnapshotTests: XCTestCase {
    func testTheComposerRendersTheDraftThenTheLiveWordsMidDictation() throws {
        let idiom = UIDevice.current.userInterfaceIdiom == .pad ? "ipad" : "iphone"
        let width: CGFloat = idiom == "ipad" ? 820 : 390
        let voice = PhoneVoice()
        voice.simulateRecognition(["and book a table", "and book a table for four tonight"], mode: .dictation)
        let shown = PhoneDictationLive.composerText(draft: "Typed draft:", partial: voice.partial)
        XCTAssertEqual(shown, "Typed draft: and book a table for four tonight")
        let row = VStack(alignment: .leading, spacing: 6) {
            Text("test-render · composer mid-dictation (#13703)").font(.caption).foregroundStyle(.red)
            HStack(alignment: .bottom, spacing: 4) {
                Image(systemName: "paperclip").frame(width: 36, height: 44)
                PhoneDraftEditor(text: .constant(shown), editing: .constant(false)) { _ in }.padding(.vertical, 12)
                Image(systemName: "mic.fill").frame(width: 44, height: 44)
            }
            .padding(5)
            .background(Foundry.raised, in: .rect(cornerRadius: 25))
            .overlay { RoundedRectangle(cornerRadius: 25).stroke(Color.green, lineWidth: 2) }
        }
        .padding(16).frame(width: width).background(Foundry.canvas)
        let host = UIHostingController(rootView: row)
        let size = host.sizeThatFits(in: CGSize(width: width, height: 400))
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene, "test host has a window scene")
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(origin: .zero, size: CGSize(width: width, height: max(size.height, 200)))
        window.rootViewController = host
        window.makeKeyAndVisible()
        host.view.frame = window.bounds
        host.view.layoutIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        let image = UIGraphicsImageRenderer(bounds: window.bounds).image { _ in
            window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
        }
        let png = try XCTUnwrap(image.pngData())
        try png.write(to: FileManager.default.temporaryDirectory.appendingPathComponent("composer-dictation-\(idiom).png"))
        let attachment = XCTAttachment(image: image)
        attachment.name = "composer-dictation-\(idiom)"
        attachment.lifetime = .keepAlways
        add(attachment)
        window.isHidden = true
    }
}
