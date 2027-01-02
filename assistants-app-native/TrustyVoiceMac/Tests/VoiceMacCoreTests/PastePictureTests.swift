import AppKit
import SoundScope
import SwiftUI
import Testing
@testable import VoiceMacCore

/// Why: the look of a paste can be judged without the app, a window or a screen capture.
/// What: brings the real controller on a fake Mac into each state, and draws its band and its word with the drawings of the
/// app into PNG files, in the places of Mini and of Full. A file cannot hold the glass of macOS, so Mini is only its film
/// here; the buttons of its lower half and the notice of a kept text are not drawn. `TRUSTY_VOICE_PICTURES` names the folder.
/// The ends of the lines in Mini are looked for without it too.
@MainActor struct PastePictureTests {
    nonisolated static let folder = ProcessInfo.processInfo.environment["TRUSTY_VOICE_PICTURES"]

    private struct Shot {
        let name: String, band: Band, word: String
        var seconds = 0.0, isCalm = false
        /// Drawn by the view of the app for a window that counts as hidden.
        var isHidden = false
        /// In Mini in the place of the band.
        var held: HeldWords?
    }

    @Test(.enabled(if: PastePictureTests.folder != nil)) func theStatesAreDrawnIntoFiles() async throws {
        let path = try #require(Self.folder)
        let folder = URL(filePath: path, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        var files = 0
        for shot in await shots() {
            for scheme in [ColorScheme.dark, .light] {
                let look = scheme == .dark ? "dark" : "light"
                try save(BandPicture(shot: shot, isRound: true, scheme: scheme), scheme, folder, "\(shot.name)-mini-\(look)")
                try save(BandPicture(shot: shot, isRound: false, scheme: scheme), scheme, folder, "\(shot.name)-full-\(look)")
                files += 2
            }
        }
        #expect(files == 44)
    }

    enum Moment: CaseIterable { case writing, paste, lastLines, calm }

    /// The outermost coloured points of the lowest, a middle and the highest line, left and right, against the inner edge of the ring.
    @Test(arguments: Moment.allCases, [ColorScheme.dark, .light]) func bothEndsInMiniMeetTheRing(moment: Moment, scheme: ColorScheme) throws {
        let began = Date(timeIntervalSinceReferenceDate: 0), radius: CGFloat = 143, isCalm = moment == .calm
        let roll = PasteRoll(began: began, isPaste: moment == .paste || moment == .lastLines,
                             ended: moment == .lastLines ? began.addingTimeInterval(1) : nil)
        let seconds: Double = switch moment {
        case .writing, .calm: 1
        case .paste: 1.2
        case .lastLines: 1.1
        }
        let shot: Shot = .init(name: "ends", band: .rolling(roll), word: "Writing", seconds: seconds, isCalm: isCalm)
        let image = try render(BandPicture(shot: shot, isRound: true, scheme: scheme), scheme)
        let width = image.width, height = image.height, colors = try colors(of: image)
        // From the middle of the face to the middle of a pixel, in points.
        func place(_ pixel: Int, _ count: Int) -> CGFloat { (CGFloat(pixel) + 0.5 - CGFloat(count) / 2) / 2 }

        let all: [PasteLines.Line] = isCalm ? PasteLines.still : roll.lines(at: began.addingTimeInterval(seconds))
        let strongest = all.map(\.opacity).max() ?? 0
        let lines: [PasteLines.Line] = all.filter { $0.opacity > 0.4 * strongest }.sorted { $0.height < $1.height }
        try #require(lines.count >= 7)
        for line in [lines[0], lines[lines.count / 2], lines[lines.count - 1]] {
            let y = FaceLayout.trace.minY + PasteLines.ends(of: line, in: FaceLayout.trace.size, .dome).left.y
            // The line itself, and its glow, which is between 1 and 2 points from its middle: below it, but above the highest line,
            // because the shadow of the next line lies on the glow below that one.
            let side: CGFloat = line.id == lines[lines.count - 1].id ? -1.5 : 1.5
            let offsets: [CGFloat] = [0, side * CGFloat(line.width)]
            for offset in offsets {
                let down: CGFloat = (y + offset) * 2 + CGFloat(height) / 2
                let row = Int(down.rounded(.down)), level = place(row, height)
                let arc = (radius * radius - level * level).squareRoot()
                for isRight in [false, true] {
                    // From the middle of the face outwards.
                    let half: Int = width / 2, start: Int = row * width + (isRight ? half : half - 1), step: Int = isRight ? 1 : -1
                    let points: [Int] = (0..<half).map { (index: Int) -> Int in colors[start + step * index] }
                    let inside = points[Int((arc - 12) * 2)]
                    try #require(inside > 15, "the line is there, more colour than the grey ring has")
                    let last = try #require(points.lastIndex(where: { $0 * 2 > inside }))
                    let end: CGFloat = CGFloat(last + 1) / 2
                    #expect(abs(end - arc) <= 0.5, "height \(line.height), offset \(offset), right \(isRight)")
                }
            }
        }
        // Only the lines have a colour in this picture.
        let limit: CGFloat = radius + 0.5
        let outside: [Int] = colors.indices.filter { (index: Int) -> Bool in
            guard colors[index] > 12 else { return false }
            let x: CGFloat = place(index % width, width), y: CGFloat = place(index / width, height)
            return hypot(x, y) > limit
        }
        #expect(outside.isEmpty, "nothing over the ring or outside the face")
    }

    /// How much colour each pixel has: 0 for black, grey and white.
    private func colors(of image: CGImage) throws -> [Int] {
        let width = image.width, height = image.height
        var bytes = [UInt8](repeating: 0, count: width * height * 4)
        let space = try #require(CGColorSpace(name: CGColorSpace.sRGB))
        let isRead = bytes.withUnsafeMutableBytes { (bytes: UnsafeMutableRawBufferPointer) -> Bool in
            guard let context = CGContext(data: bytes.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
                                          space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        try #require(isRead)
        return (0..<width * height).map { (index: Int) -> Int in
            let red = Int(bytes[index * 4]), green = Int(bytes[index * 4 + 1]), blue = Int(bytes[index * 4 + 2])
            return max(red, green, blue) - min(red, green, blue)
        }
    }

    private func shots() async -> [Shot] {
        var shots: [Shot] = []
        let rig = Rig()
        await rig.record()
        shots.append(Shot(name: "1-recording", band: rig.app.band, word: rig.app.statusWord))
        rig.transcriber.hangs = true
        rig.keys.press(13, .option)
        // `seconds` counts from the stop.
        shots.append(Shot(name: "8-stopped-first-picture", band: rig.app.band, word: rig.app.statusWord))
        shots.append(Shot(name: "9-writing-after-1s", band: rig.app.band, word: rig.app.statusWord, seconds: 1))
        shots.append(Shot(name: "11-hidden-window", band: rig.app.band, word: rig.app.statusWord, isHidden: true))
        shots.append(Shot(name: "10-writing-reduce-motion", band: rig.app.calmBand, word: rig.app.statusWord, isCalm: true))
        await rig.wait { rig.transcriber.isFinishing }
        rig.pauses.isHeld = true
        rig.transcriber.releaseFinish()
        await rig.wait { rig.pauses.isWaiting }
        // So long after the key press, which came one second after the stop.
        for (number, seconds) in [(2, 0.05), (3, 0.1), (4, 0.2)] {
            shots.append(Shot(name: "\(number)-pasting-\(Int(seconds * 1_000))ms", band: rig.app.band, word: rig.app.statusWord,
                              seconds: 1 + seconds))
        }
        shots.append(Shot(name: "5-pasting-reduce-motion", band: rig.app.calmBand, word: rig.app.statusWord, isCalm: true))
        rig.pauses.release()
        await rig.app.settle()
        // The app is idle; the band as it is 0.2 seconds after a paste of 0.2 seconds.
        let began = Date(timeIntervalSinceReferenceDate: 0)
        shots.append(Shot(name: "6-idle-last-lines", band: .rolling(PasteRoll(began: began, isPaste: true, ended: began.addingTimeInterval(0.2))),
                          word: rig.app.statusWord, seconds: 0.4))
        let other = Rig()
        await other.record()
        other.mac.focused = 2
        await other.optionW()
        shots.append(Shot(name: "7-kept-text", band: other.app.band, word: other.app.statusWord, held: other.app.heldWords))
        return shots
    }

    private func render(_ view: BandPicture, _ scheme: ColorScheme) throws -> CGImage {
        let renderer = ImageRenderer(content: view.environment(\.colorScheme, scheme))
        renderer.scale = 2
        return try #require(renderer.cgImage)
    }

    private func save(_ view: BandPicture, _ scheme: ColorScheme, _ folder: URL, _ name: String) throws {
        let image = try render(view, scheme)
        let data = try #require(NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]))
        try data.write(to: folder.appending(path: name + ".png"))
    }

    private struct BandPicture: View {
        let shot: Shot
        let isRound: Bool
        let scheme: ColorScheme

        var body: some View {
            if isRound { mini } else { full }
        }

        private var mini: some View {
            let trace = FaceLayout.trace, words = FaceLayout.words
            return ZStack {
                // The real ring, because the lines have to end at it.
                FaceFilm(isRecording: shot.band == .recording, isOpen: true, clearness: FaceGlass.clearness)
                if let held = shot.held {
                    HeldFace(words: held, isReady: true, isPicture: true)
                } else {
                    band(.dome)
                        .frame(width: trace.width, height: trace.height)
                        .offset(x: trace.midX, y: trace.midY)
                        .frame(width: FacePlace.diameter, height: FacePlace.diameter)
                        .clipShape(Circle().inset(by: FacePlace.diameter / 2 - FaceLayout.radius(of: shot.band, hasMoreContrast: false)))
                        .environment(\.colorScheme, .dark)
                    Text(shot.word).font(.caption.weight(.semibold)).foregroundStyle(Color.white)
                        .shadow(color: .black.opacity(FaceGlass.shadow), radius: FaceGlass.shadowRadii.soft)
                        .offset(x: words.midX, y: words.midY)
                }
            }
            .frame(width: FacePlace.diameter, height: FacePlace.diameter)
            .padding(12)
            .background(scheme == .dark ? Color(white: 0.13) : Color.white)
        }

        private var full: some View {
            let wave = FullLayout.wave(width: 720), controls = FullLayout.controls(width: 720)
            return VStack(spacing: 0) {
                band(.line).frame(width: wave.width, height: wave.height).padding(.vertical, FullLayout.gap)
                Text(shot.word).font(.callout.weight(.semibold)).foregroundStyle(scheme == .dark ? Color.white : Color.black)
                    .frame(width: controls.width, height: controls.height, alignment: .trailing)
                    .padding(.bottom, FullLayout.bottom)
            }
            .background(Color(white: scheme == .dark ? 0.2 : 0.92))
        }

        @ViewBuilder private func band(_ form: StandingWave.Form) -> some View {
            switch shot.band {
            case .recording:
                ScopeDrawing(picture: Self.voice, form: form, isRecording: true, isCalm: false, date: Self.voice.arrival.addingTimeInterval(0.12))
            case .rolling(let roll) where shot.isHidden: PasteBand(roll: roll, form: form, isVisible: false)
            case .rolling(let roll):
                PasteDrawing(roll: roll, form: form, isCalm: shot.isCalm, date: roll.began.addingTimeInterval(shot.seconds))
            case .idle:
                ScopeDrawing(picture: SoundPicture(), form: form, isRecording: false, isCalm: false)
            }
        }

        /// A steady voice of normal loudness.
        private static let voice = SoundPicture([SoundFrame](repeating: SoundFrame(level: 0.33, low: 0.3, mid: 0.6, high: 0.1), count: 60),
                                                newest: 9, arrival: Date(timeIntervalSinceReferenceDate: 0))
    }
}
