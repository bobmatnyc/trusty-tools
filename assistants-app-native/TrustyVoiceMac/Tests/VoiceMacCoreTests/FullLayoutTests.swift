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

    /// In Mini the circle cuts the wave; its line keeps its place.
    @Test func theWaveOfMiniKeepsItsMargin() { #expect(StandingWave.sideMargin(.dome) == 4) }
}
