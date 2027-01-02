import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

/// #14811: the spoken mark of hands-free words, split from `LiveDialogueTests` under the line cap.
/// Shares its `RecognitionFixture` and `DialogueState`.
@MainActor final class LiveDialogueSpokenMarkTests: XCTestCase {
    /// #14811: words that a muted conversation holds go into the box when hands-free ends, and that box
    /// sends marked spoken. Drives `WakeDialogue.keepHeldWords` alone: the paused words never reach `reset`.
    func testHeldWordsLeftInTheBoxKeepTheirSpokenMarkOnSend() async throws {
        CountingTransport.reset()
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [CountingTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "held-words", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config)
        defer { session.close(); CountingTransport.reset() }
        let store = ChatStore(api: .init(session: session))
        let key = ThreadKey(assistant: "sample", thread: "one")
        store.messages[key] = []
        let model = DialogueState()
        @Bindable var bindings = model
        let mic = RecognitionFixture()
        let control = WakeDialogue(enabled: $bindings.enabled, muted: $bindings.muted,
            wakeOnly: $bindings.standby, acceptingMessage: $bindings.green, parkVoice: {},
            draft: Binding(get: { store.drafts[key, default: ""] }, set: { store.drafts[key] = $0 }),
            available: true, speaking: false, speech: nil,
            submit: { XCTFail("sent as voice: " + $0) }, report: { XCTFail($0) },
            microphone: mic, noteDictated: { store.draftBox.noteDictated(key) })
        let host = NSHostingView(rootView: control.environment(\.scenePhase, .active))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 60),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        for _ in 0..<100 where mic.deliver == nil { try await Task.sleep(for: .milliseconds(10)) }
        try XCTUnwrap(mic.deliver)("Hey Trustee book a table", "Hey Trustee book a table", false, nil)
        model.muted = true // the words wait as paused ones
        for _ in 0..<100 where mic.deliver != nil { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(store.drafts[key, default: ""], "", "paused words wait outside the box")
        model.enabled = false
        for _ in 0..<100 where store.drafts[key, default: ""].isEmpty { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(store.drafts[key], "book a table")
        await store.send(key)
        XCTAssertEqual(CountingTransport.marks, ["spoken"], "held words that go typed skip Touch ID")
        window.contentView = nil
    }
}
