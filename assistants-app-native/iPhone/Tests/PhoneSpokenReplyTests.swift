import XCTest
@testable import Trusty

/// Why: #13694 speaks a streaming reply sentence by sentence; order, once-only and cancel must hold.
/// What: drives `PhoneSpeechPassages` and `PhoneSpokenReply` with the synthetic final-answer chunks
/// from the #13694 voice-relay fixture (spoken-reply-13694.json, cases long, short and split).
/// Test: the methods below, plus `testStopBeforeTheFirstSentenceSilencesTheTurn` through `PhoneVoiceChat`.
@MainActor final class PhoneSpokenReplyTests: XCTestCase {
    private static let long = ["Dr.", " Lee paid 3.", "50 dollars.", " Next up is lunch.", " Bring a coat."]
    private static let fixture: [(chunks: [String], spoken: [String])] = [
        (long, ["Dr. Lee paid 3.50 dollars.", "Next up is lunch.", "Bring a coat."]),
        (["All", " set"], ["All set"]),
        (["The answer is yes", "!", " Shall we proceed", "?"], ["The answer is yes!", "Shall we proceed?"]),
    ]

    func testFixtureChunksSpeakEachSentenceOnceInOrder() {
        for (chunks, spoken) in Self.fixture {
            var splitter = PhoneSpeechPassages()
            var text = "", out: [String] = []
            for chunk in chunks {
                text += chunk
                out += splitter.take(text, final: false)
            }
            out += splitter.take(text, final: true)
            out += splitter.take(text, final: true) // A repeated completion adds nothing.
            XCTAssertEqual(out, spoken, chunks.joined())
        }
    }

    func testAbbreviationStaysInItsSentence() {
        var splitter = PhoneSpeechPassages()
        XCTAssertEqual(splitter.take("Dr. Lee and Mr. J. Smith met", final: false), [])
        XCTAssertEqual(splitter.take("Dr. Lee and Mr. J. Smith met at 3.50 p.m. today. Then", final: false),
                       ["Dr. Lee and Mr. J. Smith met at 3.50 p.m. today."])
    }

    func testFirstSentenceIsQueuedBeforeTheReplyEnds() async {
        let reply = PhoneSpokenReply()
        var starts: [String] = []
        reply.onStart = { starts.append($0) }
        var text = ""
        for chunk in Self.long.prefix(4) {
            text += chunk
            reply.progress(turn: "t1", text: text)
        }
        XCTAssertEqual(starts, ["t1"], "speech starts while the reply still streams")
        let first = await reply.next("t1")
        XCTAssertEqual(first, "Dr. Lee paid 3.50 dollars.")
    }

    func testAFinishedReplyIsNeverQueuedTwice() async {
        let reply = PhoneSpokenReply()
        var starts = 0
        reply.onStart = { _ in starts += 1 }
        var text = ""
        for chunk in Self.long {
            text += chunk
            reply.progress(turn: "t1", text: text)
        }
        XCTAssertTrue(reply.finish(turn: "t1", text: text))
        var spoken: [String] = []
        while let passage = await reply.next("t1") { spoken.append(passage) }
        XCTAssertEqual(spoken, ["Dr. Lee paid 3.50 dollars.", "Next up is lunch.", "Bring a coat."])
        XCTAssertFalse(reply.finish(turn: "t1", text: text), "a repeated completion is ignored")
        reply.progress(turn: "t1", text: text + " More.")
        XCTAssertEqual(starts, 1)
        let again = await reply.next("t1")
        XCTAssertNil(again)
    }

    func testStopBeforeTheFirstSentenceSilencesTheTurn() async {
        // Mute, standby or barge-in while the reply has no complete sentence yet.
        let chat = PhoneVoiceChat()
        chat.reply.progress(turn: "t1", text: "Dr.")
        chat.stopReading()
        chat.reply.progress(turn: "t1", text: Self.long.joined())
        let spoken = await chat.reply.next("t1")
        XCTAssertNil(spoken, "a stopped turn must not speak after unmute or wake")
    }

    func testCancelStopsQueuedSentences() async {
        let reply = PhoneSpokenReply()
        var starts = 0
        reply.onStart = { _ in starts += 1 }
        let text = Self.long.joined() + " Then home."
        reply.progress(turn: "t1", text: text) // Three sentences queued.
        let first = await reply.next("t1")
        XCTAssertEqual(first, "Dr. Lee paid 3.50 dollars.")
        reply.cancel()
        let queued = await reply.next("t1")
        XCTAssertNil(queued, "queued sentences are dropped")
        reply.progress(turn: "t1", text: text + " Late.")
        XCTAssertFalse(reply.finish(turn: "t1", text: text + " Late."))
        XCTAssertEqual(starts, 1, "the interrupted turn never restarts")
    }
}
