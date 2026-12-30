import Foundation
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

struct VoiceLineTests {
    private func text(_ quality: AppleVoice.Quality) -> String {
        VoiceLine.text(for: AppleVoice(identifier: "a", name: "Ava", language: "en-US", quality: quality))
    }

    @Test func theVoiceIsNamedAndOnlyTheDefaultOneHasAHint() {
        // Another region may have a better one installed, so the hint names the region of this voice.
        let region = SpeechLanguage.name(of: Locale(identifier: "en-US"))
        #expect(text(.premium) == "Voice: Ava, an Apple voice.")
        #expect(text(.enhanced) == "Voice: Ava, an Apple voice.")
        #expect(text(.standard).hasPrefix("Voice: Ava, an Apple voice. Better voices for \(region) may be available in iOS Settings > Accessibility > "))
        #expect(!text(.standard).contains("\n"))
    }

    @Test func aMissingVoiceIsSaid() {
        #expect(VoiceLine.text(for: nil)
            == "No suitable Apple voice for your language and region is installed, so answers are shown as text only.")
    }
}
