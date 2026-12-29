import FileTranscript
import Foundation
import Testing
@testable import VoiceMacCore

struct FullLayoutTests {
    /// The smallest window, the usual one and a very wide one.
    private let widths: [CGFloat] = [720, 760, 2560]

    /// The frame and the line in it: a margin at either of them would leave a gap at the edge of the window.
    @Test func theWaveOfFullReachesBothEdgesOfTheWindow() {
        for width in widths {
            let frame = FullLayout.wave(width: width), margin = CGFloat(StandingWave.sideMargin(.line))
            #expect(frame.minX + margin == 0)
            #expect(frame.maxX - margin == width)
        }
    }

    @Test func noButtonOrWordIsOverTheWaveOfFull() {
        for width in widths {
            let wave = FullLayout.wave(width: width), controls = FullLayout.controls(width: width)
            #expect(!wave.intersects(controls) && controls.minY > wave.maxY)
            #expect(controls.minX >= 12 && controls.maxX <= width - 12)
            #expect(FullLayout.height > controls.maxY)
        }
    }

    /// With a kept text above it, a sound file or the text of a meeting must fit into the smallest and the usual window; its
    /// turns scroll. The heights of rows are estimates for the text sizes of macOS, on the high side.
    @Test(arguments: [FullLayout.windowHeight, 620]) func nothingIsCutBelowAKeptText(window: CGFloat) {
        let room = FullLayout.partHeight(window: window), gap: CGFloat = 12, padding: CGFloat = 32
        let button: CGFloat = 28, twoLines: CGFloat = 32
        #expect(FileTranscriptView.minHeight + padding <= room, "a sound file")
        let chooser = button + gap + 1 + gap, back = button + gap, message = twoLines + gap
        #expect(FileTranscriptView.minHeight + padding + chooser + back + message <= room, "the text of a meeting")
    }

    /// The reason, one more line about the field, the text and its buttons.
    @Test func aKeptTextAndItsButtonsAreSeenWithoutScrolling() {
        let rows: [CGFloat] = [15, 30, 64, 28]
        #expect(rows.reduce(0) { $0 + 10 + $1 } <= FullLayout.messagesHeight)
    }

    /// In Mini the circle cuts the wave; its line keeps its place.
    @Test func theWaveOfMiniKeepsItsMargin() { #expect(StandingWave.sideMargin(.dome) == 4) }
}
