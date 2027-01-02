import Contacts
import ImageIO
import os
import SwiftUI
import UIKit
import UniformTypeIdentifiers
import XCTest
@testable import Trusty

/// Answers the settings reads that the phone's gateway serves, and records every request. All names are invented.
final class SettingsMac: URLProtocol, @unchecked Sendable {
    struct Record: Sendable { var requests: [String] = []; var refuses = false }
    static let record = OSAllocatedUnfairLock(initialState: Record())
    static var requests: [String] { record.withLock { $0.requests } }
    static func reset(refuses: Bool = false) { record.withLock { $0 = Record(refuses: refuses) } }

    private static let answers = [
        "/api/assistants": #"{"default":"sample","label":"sample build"}"#,
        "/api/console/assistants/settings/profile":
            #"{"name":"River Stone","email":"river-stone","timezone":"Europe/Lisbon","created_at":"2026-01-01T00:00:00Z"}"#,
        "/api/console/assistants/sample/sign-ins":
            #"{"instance":"sample","accounts":[{"provider":"google","identity":"river-stone","state":"signed_in"}]}"#,
    ]

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        guard let url = request.url else { return }
        let line = (request.httpMethod ?? "GET") + " " + url.path
        let refuses = Self.record.withLock { $0.requests.append(line); return $0.refuses }
        let answer = refuses ? nil : Self.answers[url.path]
        let body = answer ?? #"{"error":"not here","kind":"unavailable"}"#
        guard let response = HTTPURLResponse(url: url, statusCode: answer == nil ? 503 : 200, httpVersion: nil, headerFields: nil) else { return }
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    @MainActor static func store(rows: Int = 1) -> ChatStore {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [SettingsMac.self]
        let session = NativeSession(key: .simulator(.init()), base: URL(string: "https://fixture.invalid/api")!,
                                    challenge: "fixture", configuration: config)
        let store = ChatStore(api: ChatAPI(session: session))
        let key = ThreadKey(assistant: "sample", thread: "one")
        store.assistants = ["sample", "second"]
        store.threads = [ThreadItem(id: "one", assistant: "sample", name: "Garden plan", project: "Inbox", needs_user_input: nil, parent: nil)]
        store.messages[key] = (0..<rows).flatMap { row in
            [Message(id: "q\(row)", fromUser: true, text: "What can we plant in the shade?"),
             Message(id: "a\(row)", fromUser: false, text: "Ferns and hostas do well in the shade. Water them in the morning.")]
        }
        store.selection = key
        store.userName = "River Stone"
        return store
    }
}

@MainActor @Observable private final class OpenSession { var open = true }

/// Shows its content while the session is open, as `PhoneRoot` does.
private struct SessionView<Content: View>: View {
    let session: OpenSession
    @ViewBuilder let content: () -> Content
    var body: some View { if session.open { content() } else { Text("Locked") } }
}

/// Why: the gear must offer only what the phone can do, and closing it must give the chat back as it was (#14212, #14391).
/// What: hosts the real shell, chat and settings with a stub Mac.
/// Test: this file. The look is in `PhoneSettingsPictureTests`; VoiceOver needs a hand check.
@MainActor final class PhoneSettingsTests: XCTestCase {
    private let key = ThreadKey(assistant: "sample", thread: "one")
    private var window: UIWindow?
    private var folder = URL.temporaryDirectory

    override func setUp() async throws {
        folder = .temporaryDirectory.appending(path: "avatar-" + UUID().uuidString)
        SettingsMac.reset()
    }

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
        try? FileManager.default.removeItem(at: folder)
    }

    private func picture() -> AvatarPicture { AvatarPicture(file: folder.appending(path: "avatar.jpg")) }

    @discardableResult private func mount(_ view: some View) async throws -> UIWindow {
        window?.isHidden = true
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let made = UIWindow(windowScene: scene)
        made.rootViewController = UIHostingController(rootView: view)
        made.makeKeyAndVisible()
        window = made
        try await Task.sleep(for: .milliseconds(900))
        return made
    }

    private func wait(_ what: String, until done: () -> Bool) async throws {
        for _ in 0..<100 where !done() { try await Task.sleep(for: .milliseconds(100)) }
        XCTAssertTrue(done(), what)
    }

    // MARK: What the gear offers

    private func requests(_ path: [PhoneSettings.Page]) async throws -> Set<String> {
        SettingsMac.reset()
        try await mount(PhoneSettings(store: SettingsMac.store(), assistant: "sample", picture: picture(), systemSize: .large,
                                      offset: .constant(0), path: path, lock: {}, close: {}))
        return Set(SettingsMac.requests)
    }

    func testSettingsAskOnlyForWhatThePhoneMayRead() async throws {
        let directory = "GET /api/assistants"
        let first = try await requests([])
        XCTAssertEqual(first, [directory])
        for (page, read) in [(PhoneSettings.Page.profile, "GET /api/console/assistants/settings/profile"),
                             (.signIns("sample"), "GET /api/console/assistants/sample/sign-ins")] {
            let seen = try await requests([page])
            XCTAssertTrue(seen.contains(read), "\(page)")
            XCTAssertTrue(seen.isSubset(of: [read, directory]), "\(page): \(seen)")
        }
    }

    /// A row that comes up again after its answer must not start the next read.
    func testSignInsAreReadOnce() async throws {
        for refuses in [false, true] {
            SettingsMac.reset(refuses: refuses)
            try await mount(PhoneSettings(store: SettingsMac.store(), assistant: "sample", picture: picture(), systemSize: .large,
                                          offset: .constant(0), path: [.signIns("sample")], lock: {}, close: {}))
            try await Task.sleep(for: .seconds(1))
            XCTAssertEqual(SettingsMac.requests.filter { $0.hasSuffix("/sign-ins") }.count, 1, refuses ? "refused" : "answered")
        }
    }

    func testTheProfilePageUpdatesTheInitials() async throws {
        let store = SettingsMac.store()
        store.userName = "Old Name"
        try await mount(PhoneSettings(store: store, assistant: "sample", picture: picture(), systemSize: .large,
                                      offset: .constant(0), path: [.profile], lock: {}, close: {}))
        try await wait("the name of the profile") { store.userAvatar.initials == "RS" }
    }

    func testARefusedReadIsNotRepeated() async throws {
        SettingsMac.reset(refuses: true)
        try await mount(PhoneSettings(store: SettingsMac.store(), assistant: "sample", picture: picture(), systemSize: .large,
                                      offset: .constant(0), lock: {}, close: {}))
        try await Task.sleep(for: .seconds(1))
        XCTAssertEqual(SettingsMac.requests, ["GET /api/assistants"])
    }

    func testTheGroupsSayWhatTheyApplyTo() {
        XCTAssertEqual([SettingScope.thisMac, .allAssistants, .assistant("sample")].map(\.label),
                       ["This device", "All assistants", "Only Sample"]) // #14907: the name shows capitalized
    }

    func testTheGearIsLargeEnoughAndTheAvatarStandsBesideIt() {
        let size = UIHostingController(rootView: PhoneGear(avatar: .init(name: "River Stone"), picture: nil) {})
            .sizeThatFits(in: CGSize(width: 400, height: 400))
        XCTAssertEqual(size, CGSize(width: 76, height: 44))
    }

    // MARK: The way back

    private func views<Kind: UIView>(_ type: Kind.Type, in view: UIView) -> [Kind] {
        ((view as? Kind).map { [$0] } ?? []) + view.subviews.flatMap { views(type, in: $0) }
    }

    func testSettingsAndFilesLeaveTheChatAsItWas() async throws {
        let store = SettingsMac.store(rows: 40)
        store.drafts[key] = "A half written question"
        store.attachments[key] = [DraftAttachment(name: "garden.txt", data: Data([1]))]
        store.busy = [key] // a reply is running
        let picture = picture()
        var openFiles: (() -> Void)?, openSettings: (() -> Void)?
        var left = 0
        let voice = PhoneVoiceChat()
        let shell = WorkspaceShell(store: store, picture: picture, voiceChat: voice, systemSize: .large, offset: .constant(0), lock: {}) { files, settings in
            PhoneChat(store: store, assets: files, settings: settings, picture: picture, voiceChat: voice)
                .onAppear { openFiles = files; openSettings = settings }
                // The chat ends a dictation or a spoken reply when it disappears.
                .onDisappear { left += 1 }
        }
        let window = try await mount(shell)
        let root = try XCTUnwrap(window.rootViewController)
        let editor = try XCTUnwrap(views(PhoneDraftEditor.Editor.self, in: root.view).first)
        let transcript = try XCTUnwrap(views(UIScrollView.self, in: root.view)
            .filter { !($0 is UITextView) }.max { $0.contentSize.height < $1.contentSize.height })
        XCTAssertGreaterThan(transcript.contentSize.height, transcript.bounds.height * 2)
        transcript.setContentOffset(CGPoint(x: 0, y: transcript.contentSize.height / 3), animated: false)
        try await Task.sleep(for: .milliseconds(700))
        let place = transcript.contentOffset.y
        try await Task.sleep(for: .milliseconds(700))
        XCTAssertEqual(transcript.contentOffset.y, place, "the layout is settled before anything opens")
        func measures() -> String { "content \(transcript.contentSize.height), window \(transcript.bounds.height), insets \(transcript.adjustedContentInset)" }
        let before = measures()

        for (name, open) in [("settings", openSettings), ("files", openFiles)] {
            try XCTUnwrap(open, name)()
            try await wait(name + " open") { root.presentedViewController != nil }
            try await Task.sleep(for: .milliseconds(700))
            root.dismiss(animated: false)
            try await wait(name + " closed") { root.presentedViewController == nil }
            try await Task.sleep(for: .milliseconds(700))
            XCTAssertEqual(left, 0, name)
            XCTAssertTrue(views(PhoneDraftEditor.Editor.self, in: root.view).first === editor, name)
            XCTAssertEqual(editor.text, "A half written question", name)
            XCTAssertEqual(transcript.contentOffset.y, place, accuracy: 1, "\(name); before: \(before); now: \(measures())")
            XCTAssertEqual(store.drafts[key], "A half written question", name)
            XCTAssertEqual(store.attachments[key]?.map(\.name), ["garden.txt"], name)
            XCTAssertEqual(store.busy, [key], name)
            XCTAssertEqual(store.selection, key, name)
        }
        XCTAssertEqual(SettingsMac.requests.filter { !$0.hasPrefix("GET ") }, [], "nothing is sent")
    }

    // MARK: The microphone

    /// The row is as high as its content; without it nothing stands there. Each look is a new view: one outside a window
    /// does not follow a change. That the row in the open sheets follows is `testBothSheetsMakeRoomForTheMicrophoneRowAtOnce`.
    func testTheMicrophoneRowFollowsTheMicrophone() {
        let store = SettingsMac.store()
        store.selection = key
        let voice = PhoneVoiceChat()
        func shown() -> Bool {
            UIHostingController(rootView: MicrophoneRow(voiceChat: voice).frame(width: 320))
                .sizeThatFits(in: CGSize(width: 320, height: 400)).height >= 44
        }
        XCTAssertFalse(shown(), "off")
        for mode in [PhoneVoice.Mode.dictation, .standby, .awake] {
            store.drafts[key] = ""
            voice.attach(store: store, key: key)
            voice.voice.simulateRecognition(["water the ferns"], mode: mode)
            XCTAssertTrue(shown(), "\(mode)")
            voice.stopListening()
            XCTAssertFalse(shown(), "\(mode) stopped")
            XCTAssertEqual(voice.voice.mode, .off)
            XCTAssertFalse(voice.voice.listening)
            if mode == .dictation { XCTAssertEqual(store.drafts[key], "water the ferns", "the words stay") }
        }
        XCTAssertEqual(SettingsMac.requests.filter { $0.contains("/chat/") }, [], "nothing is sent")
        voice.voice.simulateRecognition([], mode: .awake)
        voice.voice.toggleMute()
        XCTAssertEqual(voice.voice.mode, .muted)
        XCTAssertFalse(shown(), "muted")
        voice.disconnect()
    }

    /// #14218: the microphone records before its first sound arrives. An open sheet shows that, and Stop ends it.
    func testTheMicrophoneIsOnBeforeItsFirstSound() async throws {
        let microphone = MadeUpMicrophone(), voice = PhoneVoiceChat(voice: PhoneVoice(microphone: microphone))
        microphone.holdsPermission = true
        voice.voice.dictate()
        try await wait("the permission question") { microphone.asked == 1 }
        XCTAssertFalse(voice.microphoneOn, "only the question is open")
        let told = expectation(description: "an open sheet follows")
        withObservationTracking { _ = voice.microphoneOn } onChange: { told.fulfill() }
        microphone.release()
        await fulfillment(of: [told], timeout: 2)
        try await wait("the microphone records") { microphone.isRunning }
        XCTAssertTrue(voice.voice.requesting, "no sound yet")
        XCTAssertTrue(voice.microphoneOn)
        voice.stopListening()
        XCTAssertFalse(microphone.isRunning)
        XCTAssertFalse(voice.microphoneOn)
        XCTAssertEqual(voice.voice.sign, .off)
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(voice.voice.mode, .off, "the start does not go on")
        XCTAssertEqual(microphone.opened, 1)
    }

    /// A lock takes the chat away while the settings stand over it.
    func testTheEndOfTheSessionEndsADictationBehindTheSettings() async throws {
        let store = SettingsMac.store(), session = OpenSession()
        let picture = picture(), voice = PhoneVoiceChat()
        var openSettings: (() -> Void)?
        let window = try await mount(SessionView(session: session) {
            WorkspaceShell(store: store, picture: picture, voiceChat: voice, systemSize: .large, offset: .constant(0), lock: {}) { files, settings in
                PhoneChat(store: store, assets: files, settings: settings, picture: picture, voiceChat: voice)
                    .onAppear { openSettings = settings }
            }
        })
        let root = try XCTUnwrap(window.rootViewController)
        voice.attach(store: store, key: key)
        voice.voice.simulateRecognition(["water the ferns"], mode: .dictation)
        try XCTUnwrap(openSettings)()
        try await wait("settings open") { root.presentedViewController != nil }
        try await Task.sleep(for: .milliseconds(700))
        XCTAssertEqual(voice.voice.mode, .dictation, "the open settings end nothing")
        session.open = false
        try await wait("the dictation ends") { voice.voice.mode == .off }
        XCTAssertFalse(voice.microphoneOn)
        XCTAssertEqual(store.drafts[key], "water the ferns")
        try await wait("the settings close") { root.presentedViewController == nil }
    }

    /// The real sheets: their content moves down for the row and back up without it.
    func testBothSheetsMakeRoomForTheMicrophoneRowAtOnce() async throws {
        let store = SettingsMac.store()
        let picture = picture(), voice = PhoneVoiceChat()
        var openFiles: (() -> Void)?, openSettings: (() -> Void)?
        let window = try await mount(WorkspaceShell(store: store, picture: picture, voiceChat: voice, systemSize: .large, offset: .constant(0), lock: {}) { files, settings in
            PhoneChat(store: store, assets: files, settings: settings, picture: picture, voiceChat: voice)
                .onAppear { openFiles = files; openSettings = settings }
        })
        let root = try XCTUnwrap(window.rootViewController)
        for (name, open) in [("settings", openSettings), ("files", openFiles)] {
            try XCTUnwrap(open, name)()
            try await wait(name + " open") { root.presentedViewController != nil }
            try await Task.sleep(for: .milliseconds(900))
            let sheet = try XCTUnwrap(root.presentedViewController?.view)
            // The title bar of the settings, the search field of the files.
            func top() -> CGFloat? {
                let marks: [UIView] = views(UINavigationBar.self, in: sheet) + views(UITextField.self, in: sheet)
                return marks.map { $0.convert($0.bounds, to: sheet).minY }.min()
            }
            let before = try XCTUnwrap(top(), name)
            voice.voice.simulateRecognition(["water"], mode: .dictation)
            try await Task.sleep(for: .milliseconds(400))
            XCTAssertGreaterThanOrEqual(try XCTUnwrap(top(), name), before + 44, name)
            voice.stopListening()
            try await Task.sleep(for: .milliseconds(400))
            XCTAssertEqual(try XCTUnwrap(top(), name), before, accuracy: 1, name)
            root.dismiss(animated: false)
            try await wait(name + " closed") { root.presentedViewController == nil }
            try await Task.sleep(for: .milliseconds(500))
        }
    }

    // MARK: The picture

    /// A wide picture that carries the owner's name in its metadata.
    private func original(_ color: UIColor = .systemTeal) throws -> Data {
        let image = UIGraphicsImageRenderer(size: CGSize(width: 900, height: 600)).image { context in
            color.setFill()
            context.fill(CGRect(x: 0, y: 0, width: 900, height: 600))
        }
        let data = NSMutableData()
        let target = try XCTUnwrap(CGImageDestinationCreateWithData(data, UTType.jpeg.identifier as CFString, 1, nil))
        let marks = [kCGImagePropertyTIFFDictionary: [kCGImagePropertyTIFFArtist: "River Stone"]] as CFDictionary
        CGImageDestinationAddImage(target, try XCTUnwrap(image.cgImage), marks)
        XCTAssertTrue(CGImageDestinationFinalize(target))
        return data as Data
    }

    func testOnlyASmallPictureWithoutMetadataIsKept() throws {
        let name = Data("River Stone".utf8)
        let data = try original()
        XCTAssertNotNil(data.range(of: name), "the original carries the name")
        let picture = picture()
        try picture.use(data)
        try picture.use(data) // the second one replaces the first
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: folder.path), ["avatar.jpg"])
        let file = folder.appending(path: "avatar.jpg")
        let stored = try Data(contentsOf: file)
        XCTAssertNil(stored.range(of: name))
        let image = try XCTUnwrap(UIImage(data: stored)?.cgImage)
        XCTAssertEqual([image.width, image.height], [256, 256])
        XCTAssertEqual(try file.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup, true)
        #if !targetEnvironment(simulator)
        let protection = try FileManager.default.attributesOfItem(atPath: file.path)[.protectionKey] as? FileProtectionType
        XCTAssertEqual(protection, .complete)
        #endif
        let next = self.picture()
        next.load()
        XCTAssertNotNil(next.image, "the next start shows it")
    }

    func testAnUnreadablePictureChangesNothing() throws {
        let picture = picture()
        try picture.use(try original())
        let file = folder.appending(path: "avatar.jpg")
        let before = try Data(contentsOf: file)
        XCTAssertThrowsError(try picture.use(Data("no picture".utf8)))
        XCTAssertEqual(try Data(contentsOf: file), before)
        XCTAssertNotNil(picture.image)
    }

    func testAPictureThatCannotBeSavedLeavesTheOldOne() throws {
        let picture = picture()
        try picture.use(try original())
        let file = folder.appending(path: "avatar.jpg")
        let before = try Data(contentsOf: file)
        // No new file fits here, as on a full disk; the old file itself could still be overwritten.
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: folder.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: folder.path) }
        XCTAssertThrowsError(try picture.use(try original(.systemRed)))
        XCTAssertEqual(try Data(contentsOf: file), before)
        XCTAssertNotNil(picture.image)
    }

    func testRemoveAndForgetMacDeleteThePicture() throws {
        let file = folder.appending(path: "avatar.jpg")
        let picture = picture()
        try picture.use(try original())
        try Data([1]).write(to: folder.appending(path: "avatar.jpg.new")) // left by an app that ended
        try picture.remove()
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: folder.path), [])
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        XCTAssertNil(picture.image)
        XCTAssertNoThrow(try picture.remove(), "there is none")

        try picture.use(try original())
        PhoneGate(picture: picture, loadPair: { nil }).forget()
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        XCTAssertNil(picture.image)
    }

    func testTheContactGivesItsPictureOrNothing() throws {
        let contact = CNMutableContact()
        contact.givenName = "River"
        XCTAssertNil(ContactPicturePicker.Coordinator.picture(of: contact))
        let data = try original()
        contact.imageData = data
        XCTAssertNotNil(ContactPicturePicker.Coordinator.picture(of: contact))
    }
}
