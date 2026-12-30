import Foundation
import Testing
@testable import VoiceMacCore

struct FaceLayoutTests {
    private var controls: [CGRect] { [FaceLayout.main] + (0..<FaceLayout.smallCount).map(FaceLayout.small) }
    private let radius = FacePlace.diameter / 2

    /// `trace` is the whole frame of the wave, so this holds for the loudest sound too.
    @Test func noControlIsOverTheWaveOrTheWords() {
        for control in controls {
            #expect(control.minY > 0, "in the lower half")
            #expect(!control.intersects(FaceLayout.trace) && !control.intersects(FaceLayout.words))
        }
        #expect(FaceLayout.trace.maxY < 0 && !FaceLayout.trace.intersects(FaceLayout.words))
    }

    @Test func theControlsAreApart() {
        for (index, one) in controls.enumerated() {
            for other in controls.dropFirst(index + 1) {
                let way = hypot(one.midX - other.midX, one.midY - other.midY)
                #expect(way >= (one.width + other.width) / 2 + 4)
            }
        }
    }

    @Test func theCaretOfTheCueIsBesideTheButtonsOnTheFoldedFace() {
        let caret = FaceLayout.ready
        for control in controls {
            #expect(hypot(caret.midX - control.midX, caret.midY - control.midY) >= (caret.width + control.width) / 2 + 4)
        }
        #expect(caret.minY > FaceLayout.recordingEdge && hypot(caret.maxX, caret.maxY) < radius - 6)
        #expect(FaceLayout.readyEdge < FaceLayout.recordingEdge)
    }

    @Test func allIsInsideTheCircle() {
        for control in controls { #expect(hypot(control.midX, control.midY) + control.width / 2 < radius - 6) }
        let words = FaceLayout.words
        for x in [words.minX, words.maxX] { #expect(hypot(x, words.minY) < radius - 2) }
    }

    @Test func aKeptTextHasFourPlacesInTheUpperHalf() {
        let rows = [FaceLayout.words, FaceLayout.heldReason, FaceLayout.heldText] + (0..<3).map(FaceLayout.heldButton)
        for (index, one) in rows.enumerated() {
            #expect(one.maxY <= FaceLayout.heldEnd)
            for x in [one.minX, one.maxX] { #expect(hypot(x, one.minY) < FaceLayout.heldRadius, "inside the plate") }
            for other in rows.dropFirst(index + 1) { #expect(!one.intersects(other)) }
            for control in controls { #expect(!one.intersects(control)) }
        }
        #expect(FaceLayout.heldRadius < radius)
        #expect((0..<3).allSatisfy { FaceLayout.main.minY - FaceLayout.heldButton($0).maxY >= 24 }, "a second click on Stop meets none")
    }

    /// The circle cuts the wave, not its frame: at its middle line the frame reaches over the cut on both sides. The line starts
    /// 4 points inside its frame.
    @Test func theWaveRunsFromEdgeToEdgeAndNotIntoTheRedOne() {
        let trace = FaceLayout.trace, cut = FaceLayout.traceRadius
        let half = (cut * cut - trace.midY * trace.midY).squareRoot()
        #expect(trace.midX == 0 && trace.width / 2 - 4 >= half)
        #expect(cut <= radius - FaceLayout.recordingEdge - 1)
        #expect(trace.height == 90, "as high as before")
    }
}
