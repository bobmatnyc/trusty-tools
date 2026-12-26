import Foundation

/// Why: #13703 shows dictated words in the composer while the user speaks, before they join the draft.
/// What: pure rules for the live partial, the composer's display text and the composer waveform.
/// Test: `PhoneDictationLiveTests`.
enum PhoneDictationLive {
    /// The live words to expose for `mode`; only dictation exposes them.
    static func partial(mode: PhoneVoice.Mode, words: String) -> String {
        mode == .dictation ? words : ""
    }

    /// The composer text: the typed draft first, then the live dictated words.
    static func composerText(draft: String, partial: String) -> String {
        VoiceDelivery.appending(partial, to: draft)
    }

    /// The composer accepts typing only when no live dictated words show.
    static func composerEditable(partial: String) -> Bool {
        partial.isEmpty
    }

    /// The composer draws its waveform only in interactive mode; dictation shows words instead.
    static func showsWave(mode: PhoneVoice.Mode) -> Bool {
        mode == .awake
    }
}
