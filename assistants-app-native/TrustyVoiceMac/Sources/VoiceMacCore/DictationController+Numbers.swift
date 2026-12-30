import LocalSpeech

extension DictationController {
    /// Called once for each dictation with a text, after its other log events, but never for one that is or may be near a
    /// password field. `reason` is nil when the text arrived. Only Whisper has numbers. Test: `QuietSpeechTests`
    func dictationEnded(_ numbers: RecognitionNumbers, kept reason: Reason?) {
        guard engine == .whisper else { return }
        ports.log.note(.recognized(LoggedNumbers(numbers, isInserted: reason == nil)))
    }
}
