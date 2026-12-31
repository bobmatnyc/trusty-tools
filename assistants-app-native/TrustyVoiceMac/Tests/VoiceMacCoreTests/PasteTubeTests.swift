import Foundation
import Testing
@testable import VoiceMacCore

/// The form of a paste: a tube that lies on its side and turns upwards at the front.
struct PasteTubeTests {
    /// More than one whole turn of 2.4 seconds.
    private let times = (0...1_300).map { Double($0) / 480 }

    /// From the axis of the tube: -90 at the lower edge, 0 at the front, 90 at the upper edge.
    private func degrees(_ line: PasteLines.Line) -> Double { asin(min(max(2 * line.height - 1, -1), 1)) * 180 / .pi }

    @Test func theHeightsFollowTheRoundSurface() {
        for time in times {
            for line in PasteLines.lines(at: time) {
                // 18 lines: one comes each 2/15 seconds and turns by 150 degrees a second.
                let angle = -90 + 150 * (time - 2.0 / 15 * Double(line.id))
                #expect(abs(line.height - (1 + sin(angle * .pi / 180)) / 2) < 1e-6)
            }
        }
    }

    @Test func theLinesSitAtEvenAngles() {
        for time in times {
            let angles = PasteLines.lines(at: time).map { degrees($0) }.sorted()
            #expect(angles.count >= 8)
            for (lower, upper) in zip(angles, angles.dropFirst()) { #expect(abs(upper - lower - 20) < 1e-3) }
        }
    }

    @Test func theFrontIsBrighterAndThickerThanTheEdges() {
        for time in times {
            let lines = PasteLines.lines(at: time).sorted { abs(degrees($0)) < abs(degrees($1)) }
            for (nearer, farther) in zip(lines, lines.dropFirst()) {
                #expect(nearer.opacity >= farther.opacity - 1e-9 && nearer.width >= farther.width - 1e-9)
            }
            #expect((lines.first?.opacity ?? 0) > 0.94 && (lines.first?.width ?? 0) > 1.17)
            for line in lines where abs(degrees(line)) > 80 { #expect(line.opacity < 0.6 && line.width < 0.72) }
        }
    }

    @Test func theFarSideIsNotDrawn() {
        for time in times {
            let lines = PasteLines.lines(at: time)
            #expect(lines.filter { $0.opacity > 1e-9 }.count <= 9)
            for line in lines { #expect(time - 2.0 / 15 * Double(line.id) < 1.2 + 1e-9, "half a turn, then it is behind the tube") }
        }
    }

    /// Also the picture of a window that counts as hidden, and the first one after a key press or a stop.
    @Test func theWholeTubeIsThereFromTheFirstMoment() {
        for time in [0, 0.001, 0.016, 0.05] {
            let seen = PasteLines.lines(at: time).map(\.opacity).filter { $0 > 0.1 }
            #expect(seen.count >= 8 && (seen.max() ?? 0) > 0.94)
        }
    }

    @Test(arguments: [StandingWave.Form.dome, .line]) func bothEndsOfEveryLineHaveTheSameHeight(form: StandingWave.Form) {
        let size = form == .dome ? FaceLayout.trace.size : FullLayout.wave(width: 760).size
        // In Mini over the edges of the band, up to the ring; in Full to the edges of the window.
        let side: CGFloat = form == .dome ? -9 : 0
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
        let low = PasteLines.ends(of: PasteLines.still[0], in: size, form), high = PasteLines.ends(of: PasteLines.still[6], in: size, form)
        #expect(low.left.y > high.left.y, "up in the band is up on the screen")
    }

    /// The half width of the inside of the ring, 143 points from the middle, at the lowest, the middle and the highest place: 24.3, 53
    /// and 81.7 points above the middle of the face.
    @Test func bothEndsInMiniLieOnTheInnerEdgeOfTheRing() {
        let trace = FaceLayout.trace, radius = FaceLayout.linesRadius(hasMoreContrast: false)
        #expect(radius == 143)
        let places: [(line: PasteLines.Line, y: CGFloat, arc: CGFloat)] = [
            (PasteLines.still[0], -24.3, 140.92), (PasteLines.still[3], -53, 132.81), (PasteLines.still[6], -81.7, 117.36)
        ]
        for (line, y, arc) in places {
            let ends = PasteLines.ends(of: line, in: trace.size, .dome)
            #expect(abs(trace.minY + ends.left.y - y) < 1e-9)
            let cut = (radius * radius - y * y).squareRoot()
            // From the middle of the face, as the circle leaves them.
            #expect(abs(max(trace.minX + ends.left.x, -cut) + arc) < 0.5 && abs(min(trace.minX + ends.right.x, cut) - arc) < 0.5)
        }
        // The straight part of the widest stroke, the shadow, reaches the ring too, so no round end is seen.
        for line in PasteLines.still + times.flatMap({ PasteLines.lines(at: $0) }) {
            let ends = PasteLines.ends(of: line, in: trace.size, .dome), half = 4 * CGFloat(line.width)
            for y in [ends.left.y - half, ends.left.y, ends.left.y + half].map({ trace.minY + $0 }) {
                let cut = (radius * radius - y * y).squareRoot()
                #expect(trace.minX + ends.left.x <= -cut && trace.minX + ends.right.x >= cut)
            }
        }
    }

    /// Writing, the paste, its last lines and Reduce Motion, against the ring as `FaceFilm` draws it: 1 point wide, 2 with Increase Contrast.
    @Test(arguments: [(false, CGFloat(143)), (true, 142)]) func noLineEndsBeforeTheRingOrOverIt(hasMoreContrast: Bool, inside: CGFloat) {
        let trace = FaceLayout.trace, roll = PasteRoll(began: .distantPast)
        #expect(FacePlace.diameter / 2 - FaceLayout.ring(isRecording: false, isReady: false, hasMoreContrast: hasMoreContrast) == inside)
        let cut = FaceLayout.radius(of: .rolling(roll), hasMoreContrast: hasMoreContrast)
        let fading = times.filter { $0 <= PasteLines.tail }.map { PasteLines.lines(at: 1 + $0, endedAt: 1) }
        for lines in times.map({ PasteLines.lines(at: $0) }) + fading + [PasteLines.still] {
            for line in lines {
                let ends = PasteLines.ends(of: line, in: trace.size, .dome), y = trace.minY + ends.left.y
                let ring = (inside * inside - y * y).squareRoot(), arc = (cut * cut - y * y).squareRoot()
                #expect(abs(max(trace.minX + ends.left.x, -arc) + ring) < 1e-9 && abs(min(trace.minX + ends.right.x, arc) - ring) < 1e-9)
            }
        }
        // The wave stays away from the red edge as before.
        for band in [Band.recording, .idle] { #expect(FaceLayout.radius(of: band, hasMoreContrast: hasMoreContrast) == 138) }
    }

    /// The circle itself is in the app, which cannot be drawn here, so this reads its source. The four lines with their indents count,
    /// one after the other: the circle has to be on the band, and not on something else or in a comment.
    @Test func miniCutsTheWaveAndTheLinesWithTheirCircle() throws {
        let package = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let source = try String(contentsOf: package.appending(path: "Sources/TrustyVoiceMac/MiniView.swift"), encoding: .utf8)
        let band = """
                                Trace(app: app, isRound: true, isVisible: isVisible).at(FaceLayout.trace)
                                    .frame(width: FacePlace.diameter, height: FacePlace.diameter)
                                    .clipShape(Circle().inset(by: FacePlace.diameter / 2 - bandRadius))
                            }
        """
        #expect(source.components(separatedBy: "\n" + band + "\n").count == 2)
        let radius = "        FaceLayout.radius(of: isCalm ? app.calmBand : app.band, hasMoreContrast: contrast == .increased)"
        #expect(source.components(separatedBy: "\n" + radius + "\n").count == 2)
    }

    @Test(arguments: [CGFloat(720), 760, 1224]) func inFullTheLinesEndAtTheEdgesOfTheWindow(width: CGFloat) {
        let size = FullLayout.wave(width: width).size
        for line in PasteLines.still + PasteLines.lines(at: 1) {
            let ends = PasteLines.ends(of: line, in: size, .line), height = 2 * line.height - 1
            #expect(ends.left == StandingWave.point(at: 0, height: height, in: size, .line))
            #expect(ends.right == StandingWave.point(at: 1, height: height, in: size, .line))
        }
    }

    /// The area of the wave is 82 points high in Mini and 64 in Full, four points from the edges of its frame. In Full the lines have
    /// the same one, in Mini 57.4 points around the same middle. At each moment those that are well seen fill it but for a few points.
    @Test func theBandHasThePlaceOfTheWaveAndInFullItsHeight() throws {
        let bands: [(form: StandingWave.Form, size: CGSize, wave: (upper: CGFloat, lower: CGFloat), upper: CGFloat, lower: CGFloat)] = [
            (.dome, FaceLayout.trace.size, (4, 86), 16.3, 73.7), (.line, FullLayout.wave(width: 760).size, (4, 68), 4, 68)
        ]
        for (form, size, wave, upper, lower) in bands {
            #expect(StandingWave.point(at: 0.5, height: 1, in: size, form) == CGPoint(x: size.width / 2, y: wave.upper))
            #expect(StandingWave.point(at: 0.5, height: -1, in: size, form) == CGPoint(x: size.width / 2, y: wave.lower))
            func edges(_ lines: [PasteLines.Line]) throws -> (upper: CGFloat, lower: CGFloat) {
                let places = lines.filter { $0.opacity > 0.3 }.map { PasteLines.ends(of: $0, in: size, form).left.y }
                return (try #require(places.min()), try #require(places.max()))
            }
            for time in times {
                let seen = try edges(PasteLines.lines(at: time))
                #expect(seen.upper >= upper && seen.lower <= lower)
                #expect(seen.lower - seen.upper > 0.93 * (lower - upper))
            }
            let still = try edges(PasteLines.still)
            #expect(abs(still.upper - upper) < 1e-9 && abs(still.lower - lower) < 1e-9)
        }
    }

    /// The owner's wish: 30 percent less than the wave in Mini, nothing less in Full, turning and with Reduce Motion.
    @Test func inMiniTheLinesHaveSeventyPercentOfTheHeightOfTheWave() {
        let bands: [(form: StandingWave.Form, size: CGSize, share: CGFloat)] = [
            (.dome, FaceLayout.trace.size, 0.7), (.line, FullLayout.wave(width: 760).size, 1)
        ]
        for (form, size, share) in bands {
            let middle = StandingWave.point(at: 0.5, height: 0, in: size, form).y
            for line in PasteLines.still + times.flatMap({ PasteLines.lines(at: $0) }) {
                let wave = StandingWave.point(at: 0.5, height: 2 * line.height - 1, in: size, form).y
                #expect(abs((PasteLines.ends(of: line, in: size, form).left.y - middle) - share * (wave - middle)) < 1e-9)
            }
        }
    }

    /// In the middle of the band, in points. The dark shadow of a turning line in Mini is up to 9.6 wide, so there some glass stays free.
    @Test func theLinesAreCloserAndStillApart() {
        let bands: [(form: StandingWave.Form, size: CGSize, limits: ClosedRange<Double>)] = [
            (.dome, FaceLayout.trace.size, 9.1...10.15), (.line, FullLayout.wave(width: 760).size, 10...11.5)
        ]
        for (form, size, limits) in bands {
            func places(_ lines: [PasteLines.Line]) -> [Double] { lines.map { Double(PasteLines.ends(of: $0, in: size, form).left.y) }.sorted() }
            for time in times {
                let middle = places(PasteLines.lines(at: time).filter { abs(degrees($0)) <= 20.001 })
                for (upper, lower) in zip(middle, middle.dropFirst()) { #expect(limits.contains(lower - upper)) }
            }
            let still = places(PasteLines.still)
            for (upper, lower) in zip(still, still.dropFirst()) { #expect(limits.contains(lower - upper)) }
        }
    }

    /// Reduce Motion.
    @Test func theStillLinesHaveEvenHeights() {
        #expect(PasteLines.still.map(\.id) == Array(0...6) && PasteLines.still.allSatisfy { $0.width == 1 })
        let opacities = [0.5, 0.872678, 0.971405, 1, 0.971405, 0.872678, 0.5]
        for (line, opacity) in zip(PasteLines.still, opacities) {
            #expect(abs(line.height - Double(line.id) / 6) < 1e-9)
            #expect(abs(line.opacity - opacity) < 1e-5)
        }
    }
}
