import Foundation
import Testing
@testable import VoiceMacCore

/// The glass itself is not in these numbers: they count the desktop as if it came through unchanged, which is the worst case.
/// The limits for reading are 4.5 for words and 3 for signs and lines. The ground is what a letter or a line really has around
/// it: the desktop through the face, less its own shadow. The film alone no longer has to do it, so the face can be clear.
struct FaceGlassTests {
    private func light(_ red: Double, _ green: Double, _ blue: Double) -> Double {
        let parts = [red, green, blue].map { $0 <= 0.04045 ? $0 / 12.92 : pow(($0 + 0.055) / 1.055, 2.4) }
        return 0.2126 * parts[0] + 0.7152 * parts[1] + 0.0722 * parts[2]
    }
    private func contrast(_ one: Double, _ other: Double) -> Double { (max(one, other) + 0.05) / (min(one, other) + 0.05) }
    /// Black, white and all between, as in a busy picture.
    private let desktops = (0...10).map { Double($0) / 10 }
    /// What the user can choose, with both ends and the default.
    private let choices = [FaceGlass.clearnessRange.lowerBound, 0.4, 0.6, FaceGlass.clearness, FaceGlass.clearnessRange.upperBound]

    @Test func wordsAndSymbolsAreClearOnEachDesktop() {
        for (desktop, clearness) in desktops.flatMap({ desktop in choices.map { (desktop, $0) } }) {
            let film = desktop * clearness, shade = 1 - FaceGlass.shadowAtTheEdge
            let face = film * shade, button = (film + (1 - film) * FaceGlass.buttonLight) * shade
            let word = FaceGlass.wordLight, symbol = FaceGlass.recordingSymbol
            #expect(contrast(light(word, word, word), light(face, face, face)) >= 4.5, "also the word Recording")
            #expect(contrast(light(symbol.x, symbol.y, symbol.z), light(face, face, face)) >= 3)
            #expect(contrast(light(1, 1, 1), light(button, button, button)) >= 3)
        }
    }

    /// Also the large hourglass while the app starts, and the microphone while it writes.
    @Test func aSymbolThatIsOffIsStillSeenOnEachDesktop() {
        for (desktop, clearness) in desktops.flatMap({ desktop in choices.map { (desktop, $0) } }) {
            let film = desktop * clearness, left = FaceGlass.disabledSymbol
            let button = film + (1 - film) * FaceGlass.buttonLight
            let symbol = button + (1 - button) * left, ground = button * (1 - FaceGlass.shadowAtTheEdge * left)
            #expect(contrast(light(symbol, symbol, symbol), light(ground, ground, ground)) >= 3)
        }
        #expect(FaceGlass.disabledSymbol <= 0.7, "it must look different from a button that is on")
    }

    /// The plate alone does it: strokes this thin get too little of a soft shadow.
    @Test func theVersionIsClearOnEachDesktop() {
        for (desktop, clearness) in desktops.flatMap({ desktop in choices.map { (desktop, $0) } }) {
            let ground = desktop * clearness * (1 - FaceGlass.versionPlate), word = FaceGlass.wordLight
            #expect(contrast(light(word, word, word), light(ground, ground, ground)) >= 4.5)
        }
    }

    /// Against the dark line inside it.
    @Test func theRimOfTheReadyCueIsClearOnEachDesktop() {
        let rim = FaceGlass.readyRim
        for (desktop, clearness) in desktops.flatMap({ desktop in choices.map { (desktop, $0) } }) {
            let ground = desktop * clearness * (1 - FaceGlass.readyShade)
            #expect(contrast(light(rim.x, rim.y, rim.z), light(ground, ground, ground)) >= 3)
        }
    }

    /// The colours of low, middle and high sound; the wave has a white line on top as well.
    @Test func theWaveIsClearOnEachDesktop() {
        for (desktop, clearness) in desktops.flatMap({ desktop in choices.map { (desktop, $0) } }) {
            let ground = desktop * clearness * (1 - FaceGlass.waveShadowInTheMiddle), dark = light(ground, ground, ground)
            #expect(contrast(light(0, 0.74, 0.92), dark) >= 3)
            #expect(contrast(light(1, 0.3, 0.62), dark) >= 3)
            #expect(contrast(light(0.72, 0.72, 0.72), dark) >= 4.5, "the white line at its weakest")
        }
    }

    /// With 0.42 the face looked black. Three quarters of the desktop must come through, so that glass is seen as glass.
    @Test func theFaceIsClearlyGlass() { #expect(FaceGlass.clearness >= 0.75) }

    /// A shadow with an edge would be a box again: it ends inside the frame of the wave and starts weakly.
    @Test func theShadowOfTheWaveHasNoEdge() {
        #expect(FaceGlass.waveShadow <= 0.25)
        #expect(zip(FaceGlass.waveShadowWidths, FaceGlass.waveShadowWidths.dropFirst()).allSatisfy { $0 > $1 })
        #expect(FaceGlass.waveShadowWidths.allSatisfy { $0 <= 8 })
    }

    /// Without any shadow the words are clear too.
    @Test func moreContrastIsMuchLessClear() {
        let face = FaceGlass.clearnessWithMoreContrast
        #expect(face < FaceGlass.clearness / 4)
        #expect(contrast(1, light(face, face, face)) >= 7)
    }
}
