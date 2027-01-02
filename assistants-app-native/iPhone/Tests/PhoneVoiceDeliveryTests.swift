import XCTest
@testable import Trusty

/// Why: #13703: only the voice conversation sends by itself.
/// What: drives `PhoneVoice` through its debug seam, alone and wired to a store by `PhoneVoiceChat`.
/// Test: this file.
@MainActor final class PhoneVoiceDeliveryTests: XCTestCase {
    private let key = ThreadKey(assistant: "fixture", thread: "t")

    func testDictationNeverSendsByItself() {
        let voice = PhoneVoice()
        voice.onUtterance = { XCTFail("dictation sent " + $0) }
        voice.simulateRecognition(["for tonight"], mode: .dictation)
        voice.simulateTurnEnd()
        XCTAssertEqual(voice.mode, .off)
    }

    func testTheConversationStillSendsByItself() {
        let voice = PhoneVoice()
        var sent: [String] = []
        voice.onUtterance = { sent.append($0) }
        voice.onKeep = { XCTFail("kept " + $0) }
        voice.simulateRecognition(["what is next"], mode: .awake)
        voice.simulateTurnEnd()
        XCTAssertEqual(sent, ["what is next"])
        voice.stop()
    }

    func testWordsJoinTheirOwnThreadsDraftHoweverListeningEnds() {
        let endings: [(String, PhoneVoice.Mode, (PhoneVoiceChat) -> Void)] = [
            ("end of dictation", .dictation, { $0.voice.simulateTurnEnd() }),
            ("stop", .dictation, { $0.voice.stop() }),
            ("failure", .dictation, { $0.voice.simulateFailure() }),
            ("thread change or lock", .dictation, { $0.disconnect() }),
            ("conversation turned off", .awake, { $0.voice.toggleDialogue() }),
            ("conversation muted", .awake, { $0.voice.toggleMute() }),
            ("conversation failure", .awake, { $0.voice.simulateFailure() })
        ]
        for (name, mode, end) in endings {
            let store = fixtureStore()
            store.selection = key
            store.drafts[key] = "Typed"
            let chat = PhoneVoiceChat()
            chat.attach(store: store, key: key)
            chat.voice.simulateRecognition(["two words"], mode: mode)
            store.selection = ThreadKey(assistant: "fixture", thread: "other")
            end(chat)
            XCTAssertEqual(store.drafts, [key: "Typed two words"], name)
            XCTAssertEqual(store.draftBox.input(of: key, voice: false), .spoken, "#14811: " + name)
        }
    }

    func testDraftsOutliveTheirStore() {
        let box = DraftBox()
        let first = fixtureStore(box)
        first.drafts[key] = "Unsent"
        first.attachments[key] = [DraftAttachment(name: "a.txt", data: Data([1]))]
        let next = fixtureStore(box)
        XCTAssertEqual(next.drafts[key], "Unsent")
        XCTAssertEqual(next.attachments[key]?.map(\.name), ["a.txt"])
    }

    private func fixtureStore(_ box: DraftBox? = nil) -> ChatStore {
        let session = NativeSession(key: .simulator(.init()), base: URL(string: "http://127.0.0.1:1/api")!, challenge: "fixture")
        return ChatStore(api: ChatAPI(session: session), draftBox: box)
    }
}
