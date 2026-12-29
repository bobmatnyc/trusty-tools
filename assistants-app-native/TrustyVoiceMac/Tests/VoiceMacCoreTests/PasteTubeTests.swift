import Foundation
import Testing
@testable import VoiceMacCore

/// The form of a paste: a tube that lies on its side and turns upwards at the front.
struct PasteTubeTests {
    /// More than one whole turn of 2.4 seconds, after the tube has appeared.
    private let times = (0...1_300).map { 0.1 + Double($0) / 480 }

    /// From the axis of the tube: -90 at the lower edge, 0 at the front, 90 at the upper edge.
    private func degrees(_ line: PasteLines.Line) -> Double { asin(min(max(2 * line.height - 1, -1), 1)) * 180 / .pi }

    @Test func theHeightsFollowTheRoundSurface() {
        for time in times {
            for line in PasteLines.lines(at: time) {
                // A line comes each 0.2 seconds and turns by 150 degrees a second.
                let angle = -90 + 150 * (time - 0.2 * Double(line.id))
                #expect(abs(line.height - (1 + sin(angle * .pi / 180)) / 2) < 1e-6)
            }
        }
    }

    @Test func theLinesSitAtEvenAngles() {
        for time in times {
            let angles = PasteLines.lines(at: time).map { degrees($0) }.sorted()
            #expect(angles.count >= 5)
            for (lower, upper) in zip(angles, angles.dropFirst()) { #expect(abs(upper - lower - 30) < 1e-3) }
        }
    }

    @Test func theFrontIsBrighterAndThickerThanTheEdges() {
        for time in times {
            let lines = PasteLines.lines(at: time).sorted { abs(degrees($0)) < abs(degrees($1)) }
            for (nearer, farther) in zip(lines, lines.dropFirst()) {
                #expect(nearer.opacity >= farther.opacity - 1e-9 && nearer.width >= farther.width - 1e-9)
            }
            #expect((lines.first?.opacity ?? 0) > 0.94 && (lines.first?.width ?? 0) > 1.17)
            for line in lines where abs(degrees(line)) > 80 { #expect(line.opacity < 0.1 && line.width < 0.72) }
        }
    }

    @Test func theFarSideIsNotDrawn() {
        for time in times {
            let lines = PasteLines.lines(at: time)
            #expect(lines.filter { $0.opacity > 1e-9 }.count <= 6)
            for line in lines { #expect(time - 0.2 * Double(line.id) < 1.2 + 1e-9, "half a turn, then it is behind the tube") }
        }
    }

    @Test func theTubeFadesInFromNothing() {
        #expect(PasteLines.lines(at: 0).allSatisfy { $0.opacity == 0 })
        var before = 0.0
        for step in 1...10 {
            let most = PasteLines.lines(at: Double(step) / 100).map(\.opacity).max() ?? 0
            #expect(most > before)
            before = most
        }
        #expect(before > 0.94)
    }

    @Test(arguments: [StandingWave.Form.dome, .line]) func bothEndsOfEveryLineHaveTheSameHeight(form: StandingWave.Form) {
        let size = form == .dome ? FaceLayout.trace.size : FullLayout.wave(width: 760).size
        let side: CGFloat = form == .dome ? 4 : 0
        for time in times {
            for line in PasteLines.lines(at: time) {
                let ends = PasteLines.ends(of: line, in: size, form)
                #expect(ends.left.y == ends.right.y)
                #expect(ends.left.x == side && ends.right.x == size.width - side)
                // The widest stroke is the shadow in Mini, 8 points.
                let half = 4 * CGFloat(line.width)
                #expect(ends.left.y - half >= 0 && ends.left.y + half <= size.height)
            }
        }
        let low = PasteLines.ends(of: PasteLines.still[0], in: size, form), high = PasteLines.ends(of: PasteLines.still[3], in: size, form)
        #expect(low.left.y > high.left.y, "up in the band is up on the screen")
    }

    /// Reduce Motion: the values of build 17.
    @Test func theStillLinesAreAsTheyWere() {
        #expect(PasteLines.still.map(\.id) == [0, 1, 2, 3])
        #expect(PasteLines.still.map(\.height) == [0.125, 0.375, 0.625, 0.875])
        #expect(PasteLines.still.map(\.width) == [1, 1, 1, 1])
        for (line, opacity) in zip(PasteLines.still, [0.683594, 1, 0.925926, 0.188615]) { #expect(abs(line.opacity - opacity) < 1e-5) }
    }
}
