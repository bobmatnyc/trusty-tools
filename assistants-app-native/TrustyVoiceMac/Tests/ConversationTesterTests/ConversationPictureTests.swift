import AppKit
import SwiftUI
import Testing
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
        }
    ]
}

/// Why: the look of each state can be judged without the app, a window or a screen capture.
/// What: draws `ConversationView` at the room that the smallest window of Full leaves without a message, in light and dark. An
/// empty picture and two equal pictures fail always. `TRUSTY_VOICE_PICTURES` names a folder for the files.
/// A picture cannot hold a scroll view or a text field, so it has their content only.
@MainActor struct ConversationPictureTests {
    nonisolated static let folder = ProcessInfo.processInfo.environment["TRUSTY_VOICE_PICTURES"]
    /// 720 by 560, without the head of Full, the choice of the tester and the edges.
    private static let size = CGSize(width: 688, height: 334)

    @Test func eachStateIsDrawnInLightAndDark() throws {
        let folder = Self.folder.map { URL(filePath: $0, directoryHint: .isDirectory) }
        if let folder { try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true) }
        var pictures: Set<Data> = []
        for shot in ConversationShot.all {
            for scheme in [ColorScheme.light, .dark] {
                let name = "conversation-\(shot.name)-\(scheme == .dark ? "dark" : "light")"
                let image = try picture(ConversationView(state: shot.state, isPicture: true) { _ in }, scheme)
                #expect(try ink(image) > Self.leastInk, "\(name) is empty")
                let data = try png(image)
                let isNew = pictures.insert(data).inserted
                #expect(isNew, "\(name) looks like another state")
                if let folder { try data.write(to: folder.appending(path: name + ".png")) }
            }
        }
        #expect(pictures.count == 2 * ConversationShot.all.count)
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
        #expect(try ink(picture(Color.clear, scheme)) <= Self.leastInk)
    }

    /// The part of the points that must differ from the ground.
    private static let leastInk = 0.005

    private func png(_ image: CGImage) throws -> Data {
        try #require(NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]))
    }

    private func picture(_ view: some View, _ scheme: ColorScheme) throws -> CGImage {
        let renderer = ImageRenderer(content: view
            .frame(width: Self.size.width, height: Self.size.height, alignment: .topLeading)
            .padding(16)
            .background(ConversationColors.of(scheme).ground.color)
            .environment(\.colorScheme, scheme))
        renderer.scale = 2
        return try #require(renderer.cgImage)
    }

    /// How much of the picture is not its ground, which is the colour of the first point. Every seventh point is enough.
    private func ink(_ image: CGImage) throws -> Double {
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
        var seen = 0, marked = 0
        for start in stride(from: 0, to: points.count, by: 28) {
            seen += 1
            if (0..<4).contains(where: { abs(Int(points[start + $0]) - Int(points[$0])) > 24 }) { marked += 1 }
        }
        return Double(marked) / Double(max(seen, 1))
    }
}
