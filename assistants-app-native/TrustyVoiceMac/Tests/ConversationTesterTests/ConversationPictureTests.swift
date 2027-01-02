import AppKit
import SwiftUI
import Testing
import VoiceMacCore
@testable import ConversationTester

/// One state with sample text only.
struct ConversationShot: Sendable {
    let name: String
    let state: ConversationState

    init(_ name: String, _ phase: ConversationState.Phase, change: (inout ConversationState) -> Void = { _ in }) {
        var state = ConversationState(phase: phase)
        change(&state)
        self.name = name
        self.state = state
    }

    private static let question = ConversationState.Turn(id: 1, speaker: .user, text: "What is a sample?")
    private static func answer(_ mark: ConversationState.Turn.Mark? = nil) -> ConversationState.Turn {
        .init(id: 2, speaker: .assistant, text: "A sample is a small part that shows what the whole is like.", mark: mark)
    }

    static let all: [ConversationShot] = [
        .init("01-pairing-code", .needsPairing),
        .init("02-pairing-address", .needsPairing) { $0.pairing = .confirm(address: "mac.example") },
        .init("03-pairing-approval", .needsPairing) { $0.pairing = .approval(fingerprint: "AB12 CD34 EF56 7890") },
        .init("04-pairing-no-touch-id", .needsPairing) { $0.canUseTouchID = false },
        .init("05-off", .off) {
            $0.centsPerTurn = 8...12
            $0.dailyLimit = 20
        },
        .init("06-opening", .opening),
        .init("07-listening", .listening) {
            $0.isMicrophoneOpen = true
            $0.level = 0.5
            $0.heard = "What is a"
        },
        .init("08-thinking", .waiting) {
            $0.isMicrophoneOpen = true
            $0.turns = [question]
        },
        .init("09-speaking", .speaking) {
            $0.isMicrophoneOpen = true
            $0.level = 0.1
            $0.turns = [question, answer()]
            $0.cost = .init(turns: 1, dollars: 0.1)
        },
        .init("10-paused", .pausedByOtherApp) { $0.turns = [question, answer()] },
        .init("11-closing", .closing) {
            $0.isMicrophoneOpen = true
            $0.turns = [question, answer(.stopped)]
        },
        .init("12-error", .error("The sample connection has ended")) { $0.turns = [question] },
        .init("13-not-sent", .listening) {
            $0.isMicrophoneOpen = true
            $0.notice = "This is a sample notice."
            $0.turns = [
                .init(id: 3, speaker: .user, text: "A small part.", mark: .ownVoice),
                .init(id: 4, speaker: .user, text: "And another sample?", mark: .notConfirmed),
                .init(id: 5, speaker: .user, text: "A third sample.", mark: .notSent(reason: "The sample Mac is away"))
            ]
        },
        .init("14-no-marin", .listening) {
            $0.isMicrophoneOpen = true
            $0.turns = [question, answer(.marinUnavailable(reason: "No sound came in time"))]
        },
        .init("15-not-to-the-end", .listening) {
            $0.isMicrophoneOpen = true
            $0.turns = [question, answer(.notSpokenToEnd)]
        },
        .init("19-locked", .locked) { $0.isPaired = true },
        .init("20-connecting", .connecting),
        .init("21-revoked", .revoked) { $0.isPaired = true },
        .init("22-echo-choice", .error(ConversationTexts.echoChoice)) {
            $0.isPaired = true
            $0.offersEchoChoice = true
        }
    ]
}

/// Why: the look of each state can be judged without the app, a window or a screen capture.
/// What: draws `ConversationView` at the room that the smallest window of Full leaves beside the list of the modes and without a
/// message, in light and dark. An empty picture, two equal pictures and a state that is too wide fail always.
/// `TRUSTY_VOICE_PICTURES` names a folder for the files. The page for the pairing is longer than the window and scrolls there; its
/// pictures are higher and show all of it, and two more show its first screen.
/// A picture cannot hold a scroll view or a text field, so it has their content only.
@MainActor struct ConversationPictureTests {
    nonisolated static let folder = ProcessInfo.processInfo.environment["TRUSTY_VOICE_PICTURES"]
    private static let edge: CGFloat = 16
    /// The page without its edges, in a window of 720 by 560 below the head of Full and beside the list: 511 by 383.
    private static let size = room(text: 13)

    /// `text` is the size of the letters in the list, which gets wider with them.
    private static func room(text: CGFloat) -> CGSize {
        CGSize(width: FullLayout.pageWidth(window: FullLayout.windowWidth, text: text) - 2 * edge,
               height: FullLayout.windowHeight - FullLayout.height - 1 - 2 * edge)
    }

    /// Enough for the whole page of the pairing, also with large letters. The test for its end says when it is not.
    private static func room(for state: ConversationState, _ size: CGSize = Self.size) -> CGSize {
        state.page == .pairing ? CGSize(width: size.width, height: size.width < Self.size.width ? 2400 : 1200) : size
    }

    private func write(_ data: Data, _ name: String) throws {
        guard let folder = Self.folder.map({ URL(filePath: $0, directoryHint: .isDirectory) }) else { return }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try data.write(to: folder.appending(path: name + ".png"))
    }

    @Test func eachStateIsDrawnInLightAndDark() throws {
        var pictures: Set<Data> = []
        for shot in ConversationShot.all {
            for scheme in [ColorScheme.light, .dark] {
                let name = "conversation-\(shot.name)-\(scheme == .dark ? "dark" : "light")"
                let image = try picture(ConversationView(state: shot.state, isPicture: true) { _ in }, scheme, Self.room(for: shot.state))
                let marks = try self.marks(image)
                #expect(marks.share > Self.leastInk, "\(name) is empty")
                #expect(marks.right <= Self.edge + Self.size.width, "\(name) is too wide")
                let data = try png(image)
                let isNew = pictures.insert(data).inserted
                #expect(isNew, "\(name) looks like another state")
                try write(data, name)
            }
        }
        #expect(pictures.count == 2 * ConversationShot.all.count)
    }

    @Test func thePageHasTheRoomBesideTheList() { #expect(Self.size == CGSize(width: 511, height: 383)) }

    /// The largest letters make the list wider, so the page is narrower.
    @Test func eachStateFitsBesideTheWidestList() throws {
        let size = Self.room(text: FullLayout.listText.upperBound)
        #expect(size.width == 466)
        for shot in ConversationShot.all {
            let view = ConversationView(state: shot.state, isPicture: true) { _ in }.dynamicTypeSize(.accessibility1)
            #expect(try marks(picture(view, .light, Self.room(for: shot.state, size))).right <= Self.edge + size.width, "\(shot.name) is too wide")
        }
    }

    /// No point of the list is cut, down to the last line on the page, in the usual width and with large letters.
    @Test func thePairingIsDrawnToItsEnd() throws {
        let state = ConversationState(phase: .needsPairing)
        let looks: [(CGSize, DynamicTypeSize)] = [(Self.size, .large), (Self.room(text: FullLayout.listText.upperBound), .accessibility1)]
        for scheme in [ColorScheme.light, .dark] {
            for (size, letters) in looks {
                let room = Self.room(for: state, size)
                let view = ConversationView(state: state, isPicture: true) { _ in }.dynamicTypeSize(letters)
                let image = try picture(view, scheme, room), marks = try self.marks(image)
                #expect(marks.bottom > Self.size.height, "the list is there")
                #expect(marks.bottom < room.height - 40, "the end is cut")
                if letters == .accessibility1 {
                    try write(png(image), "conversation-16-pairing-larger-text-\(scheme == .dark ? "dark" : "light")")
                }
            }
        }
    }

    /// What the user sees in the smallest window before any scrolling. The head is the only difference there: without its
    /// sentence the two pictures are the same.
    @Test func theFirstScreenOfThePairingSaysWhetherItIsPossible() throws {
        for scheme in [ColorScheme.light, .dark] {
            var state = ConversationState(phase: .needsPairing), screens: [Data] = []
            for (name, canUseTouchID) in [("17-pairing-first-screen", true), ("18-pairing-first-screen-no-touch-id", false)] {
                state.canUseTouchID = canUseTouchID
                let data = try png(picture(ConversationView(state: state, isPicture: true) { _ in }, scheme))
                screens.append(data)
                try write(data, "conversation-\(name)-\(scheme == .dark ? "dark" : "light")")
            }
            #expect(screens[0] != screens[1])
        }
    }

    /// The lines before Start are drawn, and in the smallest window too: other lines give another picture. Without the lines
    /// all three pictures are the same.
    @Test func theLinesBeforeStartAreDrawn() throws {
        func drawn(_ change: (inout ConversationState) -> Void) throws -> Data {
            var state = ConversationState(phase: .off)
            change(&state)
            return try png(picture(ConversationView(state: state, isPicture: true) { _ in }, .light))
        }
        let plain = try drawn { _ in }
        let again = try drawn { _ in }
        let price = try drawn { $0.centsPerTurn = 8...12 }
        let limit = try drawn { $0.dailyLimit = 20 }
        #expect(plain == again, "the same lines give the same picture")
        #expect(plain != price, "the line on the price is not drawn")
        #expect(plain != limit, "the line on the limit is not drawn")
    }

    /// The check for ink can fail: a view that draws nothing is found.
    @Test(arguments: [ColorScheme.light, .dark]) func anEmptyPictureIsFound(scheme: ColorScheme) throws {
        #expect(try marks(picture(Color.clear, scheme)).share <= Self.leastInk)
    }

    /// So can the one for the width.
    @Test func aStateThatIsTooWideIsFound() throws {
        let wide = Color.black.frame(width: Self.size.width + 8, height: 20)
        #expect(try marks(picture(wide, .light)).right > Self.edge + Self.size.width)
    }

    /// The part of the points that must differ from the ground.
    private static let leastInk = 0.005

    private func png(_ image: CGImage) throws -> Data {
        try #require(NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]))
    }

    private func picture(_ view: some View, _ scheme: ColorScheme, _ size: CGSize = Self.size) throws -> CGImage {
        let renderer = ImageRenderer(content: view
            .frame(width: size.width, height: size.height, alignment: .topLeading)
            .padding(Self.edge)
            .background(ConversationColors.of(scheme).ground.color)
            .environment(\.colorScheme, scheme))
        renderer.scale = 2
        return try #require(renderer.cgImage)
    }

    /// What is not the ground of a picture.
    private struct Marks {
        /// The part of the points.
        var share = 0.0
        /// The last places with a mark, from the upper left corner of the picture.
        var right: CGFloat = 0, bottom: CGFloat = 0
    }

    /// The ground is the colour of the first point. Every seventh point is enough.
    private func marks(_ image: CGImage) throws -> Marks {
        let width = image.width, height = image.height
        let space = try #require(CGColorSpace(name: CGColorSpace.sRGB))
        var points = [UInt8](repeating: 0, count: width * height * 4)
        let isDrawn = points.withUnsafeMutableBytes { buffer in
            guard let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
                                          space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        try #require(isDrawn)
        var seen = 0, marked = 0, right = 0, bottom = 0
        for start in stride(from: 0, to: points.count, by: 28) {
            seen += 1
            if (0..<4).contains(where: { abs(Int(points[start + $0]) - Int(points[$0])) > 24 }) {
                marked += 1
                right = max(right, start / 4 % width)
                bottom = start / 4 / width
            }
        }
        // Two points of the picture are one of the page.
        return Marks(share: Double(marked) / Double(max(seen, 1)), right: CGFloat(right) / 2, bottom: CGFloat(bottom) / 2)
    }
}
