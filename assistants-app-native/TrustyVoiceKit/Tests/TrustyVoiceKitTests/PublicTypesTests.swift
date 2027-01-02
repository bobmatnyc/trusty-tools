import Testing
// Without @testable, as in an app: this file compiles only while an app can make every event itself.
import TrustyVoiceKit

struct PublicTypesTests {
    private struct Problem: Error {}

    @Test func anAppCanMakeEveryEventForItsOwnTests() {
        let cause = DictationError.Cause(Problem())
        let conversation: [ConversationEvent] = [
            .microphone(isOpen: true), .waiting, .listening, .text("one"), .turn(VoiceTurn(text: "one")), .speaking,
            .replyPaused, .replyResumed, .replyPartFailed(SpeechPartFailure(text: "Two.", reason: .failed(cause))),
            .replyEnded(ReplyOutcome(end: .playbackFailed(cause), failedParts: 1)),
            .recognitionFailed(.voiceProcessingUnavailable(cause)), .paused(OtherRecorder(name: "Another app")),
            .ended(ConversationOutcome(error: .notRunning))
        ]
        #expect(Set(conversation.map { "\($0)" }).count == conversation.count)
        #expect(VoiceTurn(text: "one") == VoiceTurn(text: "one", mayBeEcho: false, repeatsReply: false, isComplete: true))

        let dictation: [DictationEvent] = [
            .microphone(isOpen: true), .listening, .text("one"),
            .ended(DictationOutcome(text: "one", error: .audioFailed(cause), isComplete: false))
        ]
        #expect(Set(dictation.map { "\($0)" }).count == dictation.count)

        let capture: [CaptureEvent] = [
            .audio(CaptureChunk(index: 0, startFrame: 0, samples: [0.5])),
            .failed(.startFailed(CaptureError.Cause(Problem()))),
            .stopped(CaptureSummary(chunkCount: 1, frameCount: 1))
        ]
        #expect(capture.count == 3)
    }
}
