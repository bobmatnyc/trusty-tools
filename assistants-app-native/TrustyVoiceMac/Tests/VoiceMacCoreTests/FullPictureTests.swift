import AppKit
import SoundScope
import SwiftUI
import Testing
@testable import VoiceMacCore

/// Why: the look of Full can be judged without the app, a window or a screen capture.
/// What: draws the whole content below the toolbar at 720, 760 and 1200 points, in light and dark: the real frame, list, version, wave and Mini button,
/// with sample controls and sample pages, because a picture cannot hold the controls of macOS. The title bar is a sample too.
/// `TRUSTY_VOICE_PICTURES` names the folder of the files; an empty picture fails without it too.
@MainActor struct FullPictureTests {
    nonisolated static let folder = ProcessInfo.processInfo.environment["TRUSTY_VOICE_PICTURES"]
    nonisolated private static let bar: CGFloat = 52

    private struct Shot {
        let name: String
        var width: CGFloat = 720, height = FullLayout.windowHeight
        var section = FullSection.dictation
        var isRecording = false, isActive = true, hasMessage = false
        var version = AppVersion(number: "0.1", build: "20")
        var scheme = ColorScheme.light
        var textSize = DynamicTypeSize.large
        var size: CGSize { CGSize(width: width, height: FullPictureTests.bar + height) }
    }

    private static let shots: [Shot] = [ColorScheme.light, .dark].flatMap { (scheme: ColorScheme) -> [Shot] in
        let look = scheme == .dark ? "dark" : "light"
        let widths = [CGFloat(720), 760, 1200].flatMap { (width: CGFloat) -> [Shot] in
            // 760 and 620 are the first size of the window.
            let height = width == 760 ? 620 : FullLayout.windowHeight
            return [Shot(name: "full-\(Int(width))-voice-typing-\(look)", width: width, height: height, isRecording: true, scheme: scheme),
                    Shot(name: "full-\(Int(width))-meeting-\(look)", width: width, height: height, section: .meeting, scheme: scheme)]
        }
        return widths + [Shot(name: "full-720-larger-text-\(look)", section: .conversation, scheme: scheme, textSize: .accessibility1),
                         Shot(name: "full-720-inactive-\(look)", isActive: false, scheme: scheme),
                         Shot(name: "full-720-kept-text-\(look)", hasMessage: true, scheme: scheme)]
    }

    @Test func theWholeWindowIsDrawnInEachWidth() throws {
        let folder = Self.folder.map { URL(filePath: $0, directoryHint: .isDirectory) }
        if let folder { try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true) }
        var pictures: Set<Data> = []
        for shot in Self.shots {
            let image = try picture(shot), points = try Points(image)
            #expect(CGSize(width: image.width, height: image.height) == CGSize(width: shot.size.width * 2, height: shot.size.height * 2))
            for (part, frame) in parts(shot) { #expect(points.ink(in: frame) > Self.leastInk, "\(shot.name): \(part) is empty") }
            let data = try #require(NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]))
            let isNew = pictures.insert(data).inserted
            #expect(isNew, "\(shot.name) looks like another one")
            if let folder { try data.write(to: folder.appending(path: shot.name + ".png")) }
        }
        #expect(pictures.count == 18)
    }

    /// The check above can fail.
    @Test(arguments: [ColorScheme.light, .dark]) func anEmptyWindowIsFound(scheme: ColorScheme) throws {
        let shot = Shot(name: "empty", scheme: scheme), points = try Points(draw(Color.clear, shot))
        for (_, frame) in parts(shot) { #expect(points.ink(in: frame) <= Self.leastInk) }
    }

    /// Each row has its words, and only the chosen one the colour behind them.
    @Test func eachModeIsInSightAndOneIsMarked() throws {
        for size in [DynamicTypeSize.large, .accessibility1] {
            let text = ModeText.points(.medium, size)
            for section in FullSection.allCases {
                let points = try Points(picture(Shot(name: "list", section: section, textSize: size)))
                for mode in FullSection.allCases {
                    let row = self.row(mode, text)
                    #expect(points.ink(in: row) > Self.leastInk, "\(mode.name) is not seen")
                    // Left of the symbol, on the row itself.
                    let edge = points.colour(at: CGPoint(x: row.minX + 5, y: row.midY)), isBlue = edge.z > edge.x + 0.3
                    #expect(isBlue == (mode == section), "\(mode.name) while \(section.name) is shown")
                }
            }
        }
    }

    /// The same numerals at the same place in each mode, idle, in a recording and with a message, and nothing else differs because of them.
    @Test(arguments: [ColorScheme.light, .dark]) func theVersionIsSeenInEachModeAndMovesNothing(scheme: ColorScheme) throws {
        for (width, height) in [(FullLayout.windowWidth, FullLayout.windowHeight), (760, 620)] {
            let place = FullLayout.version(window: height, text: 13).offsetBy(dx: 0, dy: Self.bar)
            let first = try Points(picture(Shot(name: "first", width: width, height: height, scheme: scheme)))
            for section in FullSection.allCases {
                for (isRecording, hasMessage) in [(false, false), (true, false), (false, true)] {
                    var shot = Shot(name: "version", width: width, height: height, section: section, isRecording: isRecording,
                                    hasMessage: hasMessage, scheme: scheme)
                    let shown = try Points(picture(shot))
                    #expect(shown.ink(in: place) > Self.leastInk && shown.isEqual(to: first, in: place), "\(section.name)")
                    shot.version = AppVersion(number: nil, build: nil)
                    let without = try Points(picture(shot))
                    #expect(without.ink(in: place) == 0, "nothing false, and nothing else is there")
                    let around = [CGRect(x: 0, y: 0, width: width, height: place.minY),
                                  CGRect(x: 0, y: place.minY, width: place.minX, height: place.height),
                                  CGRect(x: place.maxX, y: place.minY, width: width - place.maxX, height: place.height),
                                  CGRect(x: 0, y: place.maxY, width: width, height: shot.size.height - place.maxY)]
                    for part in around { #expect(shown.isEqual(to: without, in: part), "\(section.name)") }
                }
            }
        }
    }

    @Test func nothingMovesWhenARecordingStarts() throws {
        let idle = try Points(picture(Shot(name: "idle"))), running = try Points(picture(Shot(name: "running", isRecording: true)))
        let below = CGRect(x: 0, y: Self.bar + FullLayout.height, width: 720, height: FullLayout.windowHeight - FullLayout.height)
        #expect(idle.isEqual(to: running, in: below))
        let wave = FullLayout.wave(width: 720).offsetBy(dx: 0, dy: Self.bar)
        #expect(!idle.isEqual(to: running, in: wave), "the wave runs")
        for x in [CGFloat(0), 714] {
            #expect(running.ink(in: CGRect(x: x, y: wave.minY, width: 6, height: wave.height)) > 0, "the wave reaches both edges of the window")
        }
    }

    /// Each point well inside the outline of the folded Mini is drawn, and none well outside.
    @Test func theMiniButtonHasTheShapeOfMini() throws {
        #expect(MiniMark.size.width == 2 * MiniMark.size.height)
        let folded = FacePlace.window(isOpen: false, at: .zero, in: .zero).size
        #expect(folded.width == 2 * folded.height)
        let side = FacePlace.diameter, scale = MiniMark.size.width / side
        let mini = FaceShape(openness: 0).path(in: CGRect(x: 0, y: 0, width: side, height: side))
        let points = try Points(render(MiniMark(isRecording: false), .light))
        var inside = 0, outside = 0
        for x in stride(from: CGFloat(1), to: 48, by: 1) {
            for y in stride(from: CGFloat(1), to: 24, by: 1) {
                let around = ([(-1, 0), (1, 0), (0, -1), (0, 1)] as [(CGFloat, CGFloat)]).map { (dx: CGFloat, dy: CGFloat) -> Bool in
                    mini.contains(CGPoint(x: (x + dx) / scale, y: side / 2 + (y + dy) / scale))
                }
                let isDrawn = points.alpha(at: CGPoint(x: x, y: y)) > 0.5
                if around.allSatisfy({ $0 }) {
                    inside += 1
                    #expect(isDrawn, "\(x), \(y)")
                } else if !around.contains(true) {
                    outside += 1
                    #expect(!isDrawn, "\(x), \(y)")
                }
            }
        }
        #expect(inside > 600 && outside > 50)
    }

    /// The microphone stays, and the point at the corner is there only in a recording.
    @Test func theMiniButtonShowsARecordingNotByColourAlone() throws {
        let idle = try Points(render(MiniMark(isRecording: false), .dark)), running = try Points(render(MiniMark(isRecording: true), .dark))
        let microphone = CGPoint(x: 24, y: 8), corner = CGPoint(x: 47.5, y: 0.2)
        #expect(idle.colour(at: microphone).x > 0.9 && running.colour(at: microphone).x > 0.9)
        #expect(idle.alpha(at: corner) < 0.1 && running.alpha(at: corner) > 0.9)
    }

    // MARK: Drawing and looking

    /// The part of the points that must differ from the ground.
    private static let leastInk = 0.002

    private func row(_ mode: FullSection, _ text: CGFloat) -> CGRect {
        let index = FullSection.allCases.firstIndex(of: mode) ?? 0
        var y = Self.bar + FullLayout.height + 1 + FullLayout.listEdge + CGFloat(index) * (FullLayout.rowHeight(text: text) + FullLayout.listGap)
        if mode.tester != nil { y += FullLayout.headingHeight(text: text) + FullLayout.listGap }
        return CGRect(x: FullLayout.listEdge, y: y, width: FullLayout.listWidth(text: text) - 2 * FullLayout.listEdge,
                      height: FullLayout.rowHeight(text: text))
    }

    private func parts(_ shot: Shot) -> [(String, CGRect)] {
        let text = ModeText.points(.medium, shot.textSize), list = FullLayout.listWidth(text: text)
        let top = Self.bar + FullLayout.height + 1
        return [("the Mini button", CGRect(x: 84, y: 8, width: 60, height: 36)),
                ("the wave", FullLayout.wave(width: shot.width).offsetBy(dx: 0, dy: Self.bar)),
                ("the controls", FullLayout.controls(width: shot.width).offsetBy(dx: 0, dy: Self.bar)),
                ("the list", CGRect(x: 0, y: top, width: list, height: FullLayout.listHeight(text: text))),
                ("the version", FullLayout.version(window: shot.height, text: text).offsetBy(dx: 0, dy: Self.bar)),
                ("the page", CGRect(x: list + 1, y: top, width: shot.width - list - 1, height: 200))]
    }

    private func picture(_ shot: Shot) throws -> CGImage { try draw(Window(shot: shot), shot) }

    private func draw(_ view: some View, _ shot: Shot) throws -> CGImage {
        try render(view.frame(width: shot.size.width, height: shot.size.height)
            .background(Color(white: shot.scheme == .dark ? 0.2 : 0.92))
            .environment(\.appearsActive, shot.isActive)
            .environment(\.sidebarRowSize, .medium)
            .dynamicTypeSize(shot.textSize), shot.scheme)
    }

    private func render(_ view: some View, _ scheme: ColorScheme) throws -> CGImage {
        let renderer = ImageRenderer(content: view.environment(\.colorScheme, scheme))
        renderer.scale = 2
        return try #require(renderer.cgImage)
    }

    /// The points of a picture in twice its size, from its upper left corner.
    private struct Points {
        private let bytes: [UInt8], width: Int, height: Int

        init(_ image: CGImage) throws {
            let width = image.width, height = image.height
            let space = try #require(CGColorSpace(name: CGColorSpace.sRGB))
            var bytes = [UInt8](repeating: 0, count: width * height * 4)
            let isDrawn = bytes.withUnsafeMutableBytes { (buffer: UnsafeMutableRawBufferPointer) -> Bool in
                guard let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
                                              space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
                context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
                return true
            }
            try #require(isDrawn)
            self.bytes = bytes
            self.width = width
            self.height = height
        }

        private func start(_ x: Int, _ y: Int) -> Int { (min(max(y, 0), height - 1) * width + min(max(x, 0), width - 1)) * 4 }

        func colour(at point: CGPoint) -> SIMD3<Double> {
            let start = start(Int(point.x * 2), Int(point.y * 2))
            return SIMD3(Double(bytes[start]), Double(bytes[start + 1]), Double(bytes[start + 2])) / 255
        }

        func alpha(at point: CGPoint) -> Double { Double(bytes[start(Int(point.x * 2), Int(point.y * 2)) + 3]) / 255 }

        /// How much of the frame is not like its upper left corner. Every third column is enough.
        func ink(in frame: CGRect) -> Double {
            let ground = start(Int(frame.minX * 2), Int(frame.minY * 2))
            var seen = 0, marked = 0
            for y in stride(from: Int(frame.minY * 2), to: Int(frame.maxY * 2), by: 1) {
                for x in stride(from: Int(frame.minX * 2), to: Int(frame.maxX * 2), by: 3) {
                    let point = start(x, y)
                    seen += 1
                    if (0..<3).contains(where: { abs(Int(bytes[point + $0]) - Int(bytes[ground + $0])) > 24 }) { marked += 1 }
                }
            }
            return Double(marked) / Double(max(seen, 1))
        }

        func isEqual(to other: Points, in frame: CGRect) -> Bool {
            guard width == other.width, height == other.height else { return false }
            return (Int(frame.minY * 2)..<Int(frame.maxY * 2)).allSatisfy { (y: Int) -> Bool in
                let row = start(Int(frame.minX * 2), y)..<(start(Int(frame.maxX * 2) - 1, y) + 4)
                return bytes[row] == other.bytes[row]
            }
        }
    }

    private struct Window: View {
        let shot: Shot

        var body: some View {
            let isDark = shot.scheme == .dark
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    ForEach(0..<3, id: \.self) { _ in Circle().fill(.gray).frame(width: 13, height: 13) }
                    MiniMark(isRecording: shot.isRecording).frame(width: 54, height: 32).padding(.leading, 10)
                    Text("Trusty Voice").font(.headline)
                    Spacer()
                }
                .padding(.leading, 20)
                .frame(height: FullPictureTests.bar)
                FullFrame(version: shot.version, section: shot.section, choose: { _ in }) {
                    ScopeDrawing(picture: shot.isRecording ? Self.voice : SoundPicture(), form: .line, isRecording: shot.isRecording, isCalm: false,
                                 date: Self.voice.arrival.addingTimeInterval(0.12))
                } controls: {
                    HStack(spacing: 14) {
                        Image(systemName: shot.isRecording ? "stop.fill" : "mic.fill").font(.title2).foregroundStyle(.white)
                            .frame(width: FullLayout.controlsHeight, height: FullLayout.controlsHeight)
                            .background(shot.isRecording ? Color(red: 0.8, green: 0.1, blue: 0.12) : Color(white: 0.4), in: .circle)
                        Spacer()
                        Text(shot.isRecording ? "0:07  Recording" : "Ready").font(.callout.weight(.semibold))
                    }
                } messages: { _ in
                    // As high as the messages can get.
                    if shot.hasMessage {
                        Text("A sample of a kept text").padding(16)
                            .frame(maxWidth: .infinity, minHeight: FullLayout.messagesHeight, alignment: .topLeading)
                    }
                } page: {
                    page.padding(16)
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                        .background(isDark ? Color(white: 0.12) : Color.white)
                }
            }
            .foregroundStyle(isDark ? Color.white : Color.black)
        }

        @ViewBuilder private var page: some View {
            VStack(alignment: .leading, spacing: 10) {
                if shot.section == .dictation {
                    Text("Engine: Apple")
                    Divider()
                    Text("Last text").font(.headline)
                    Text("This is a sample text. It shows how much room the last text has beside the list.").font(.title3)
                } else {
                    Text(shot.section.name).font(.headline)
                    Text("This is a sample page for a mode under Beta. Its line is long enough to show where it ends in each width of the window.")
                    Divider()
                    Text("A sample recording, 0:12:30")
                }
            }
        }

        /// A steady voice of normal loudness.
        private static let voice = SoundPicture([SoundFrame](repeating: SoundFrame(level: 0.33, low: 0.3, mid: 0.6, high: 0.1), count: 60),
                                                newest: 9, arrival: Date(timeIntervalSinceReferenceDate: 0))
    }
}
