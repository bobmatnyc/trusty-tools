import LocalSpeech

extension DictationController {
    /// The place for the log event with the numbers. Called once for each dictation with a text, after its other log
    /// events, but never for one that is or may be near a password field. `reason` is nil when the text arrived.
    /// It does nothing yet.
    func dictationEnded(_ numbers: RecognitionNumbers, kept reason: Reason?) {}
}
