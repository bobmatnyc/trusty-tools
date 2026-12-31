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

/// Why: one button for photos and files (#14351) must not narrow the message box.
/// What: hosts the real `PhoneChat` with synthetic threads; the helpers are copies from `PhoneComposerEditorTests`.
/// Test: this file.
@MainActor final class PhoneAttachMenuTests: XCTestCase {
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

    private func mount(_ store: ChatStore, size: CGSize, voice: PhoneVoice) async throws -> UIHostingController<AnyView> {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let chat = PhoneChat(store: store, assets: {}, settings: {}, picture: AvatarPicture(file: .temporaryDirectory.appending(path: "none.jpg")),
                             voiceChat: PhoneVoiceChat(voice: voice))
            .dynamicTypeSize(.large).foregroundStyle(Foundry.text).background(Foundry.canvas).tint(Foundry.accent)
        let host = UIHostingController(rootView: AnyView(chat))
        window = UIWindow(windowScene: scene)
        window.frame = CGRect(origin: .zero, size: size)
        window.overrideUserInterfaceStyle = .light
        window.rootViewController = host
        window.makeKeyAndVisible()
        window.frame = CGRect(origin: .zero, size: size)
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

    /// The microphone never opens, so the start lasts as long as the test. Release `microphone` at the end.
    private func makeVoice(_ microphone: MadeUpMicrophone) -> PhoneVoice {
        microphone.holdsOpen = true
        let voice = PhoneVoice(microphone: microphone)
        voice.startLimits = (.seconds(60), .seconds(60))
        return voice
    }

    /// #14351: photos and files share one button, so the field keeps the width it had with the paperclip alone.
    func testTheAttachMenuTakesNoWidthFromTheTextField() async throws {
        try XCTSkipIf(UIDevice.current.userInterfaceIdiom == .pad, "an iPad has other margins")
        for width in [CGFloat(320), 375, 440] {
            let store = fixture(), microphone = MadeUpMicrophone(), voice = makeVoice(microphone)
            defer { voice.stop(); microphone.release() }
            _ = try await mount(store, size: CGSize(width: width, height: 667), voice: voice)
            // Padding 10, attach 36, spaces 8; then three controls of 44 with their spaces.
            let rest = PhoneChat.composerWidth(in: width, padInset: nil) - 10 - 36 - 8 - 140
            XCTAssertEqual(try frame().width, rest, accuracy: 1, "at rest, \(width)")
            voice.simulateRecognition([], mode: .awake) // Nothing is said, so nothing is sent.
            try await settle()
            XCTAssertEqual(try frame().width, rest - 48, accuracy: 1, "in a voice conversation, with a fourth control, \(width)")
            window.isHidden = true
        }
    }
}
