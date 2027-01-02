import Testing
@testable import FileTranscript

struct VoiceSpeechTests {
    @Test func theSpeechOfASpeakerIsWithoutTheOtherVoices() {
        let transcript = FileTranscript(you: [], others: [word(" one", 1, 2), word(" two", 21, 22)],
                                        segments: [voice("x", 0, 12), voice("y", 10, 30), voice("x", 14, 16)])
        #expect(transcript.speech == [1: [0...10], 2: [12...14, 16...30]])
    }

    @Test func anOpenedFileKeepsNoSpeechTimes() {
        let transcript = FileTranscript(words: [word(" one", 1, 2)], segments: [voice("x", 0, 12)])
        #expect(transcript.speech.isEmpty)
    }
}
