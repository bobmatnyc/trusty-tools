import SwiftUI
import XCTest
@testable import TrustyDesktop

/// Why: the live row must stay one line at every width (#14098).
/// What: draws the row under a synthetic prompt in each state, light and dark, writes PNGs to
/// `TA_STEP_SNAPSHOTS` or the temporary directory, and compares the row's height with one step's.
@MainActor final class StepRowSnapshotTests: XCTestCase {
    private static func activity(_ names: [String], last: String = "running") -> TurnActivity {
        var a = TurnActivity()
        for (i, name) in names.enumerated() {
            let kind = name == "think" ? "inference" : "tool"
            a.receive(kind, .init(text: nil, error: nil, name: name, state: "running"))
            let end = i < names.count - 1 ? (name == "get_weather" ? "failed" : "done") : last
            if end != "running" { a.receive(kind, .init(text: nil, error: nil, name: name, state: end)) }
        }
        return a
    }

    private static let many = Array(repeating: ["think", "gmail_search", "gmail_read", "own_calendar", "get_weather", "slack_search"], count: 5)
        .flatMap { $0 } + ["search_drive_files"]

    private static var states: [(String, StepLine)] {
        var reply = activity(["think", "gmail_read", "think"])
        reply.receive("chunk", .init(text: "x", error: nil, name: nil, state: nil))
        return [
            ("no-events", StepLine(TurnActivity(), status: "With the assistant", stopping: false)),
            ("thinking", StepLine(activity(["think"]), status: "", stopping: false)),
            ("few", StepLine(activity(["think", "gmail_search", "gmail_read", "get_weather", "search_docs"]), status: "", stopping: false)),
            ("many", StepLine(activity(many), status: "", stopping: false)),
            ("calendar", StepLine(activity(["think", "own_calendar"]), status: "", stopping: false)),
            ("unknown", StepLine(activity(["think", "list_open_orders"]), status: "", stopping: false)),
            ("failed", StepLine(activity(["think", "gmail_read"], last: "failed"), status: "", stopping: false)),
            ("stopping", StepLine(activity(["think", "gmail_read"]), status: "", stopping: true)),
            ("reply", StepLine(reply, status: "", stopping: false)),
        ]
    }

    /// Two tools open at once, one of them failed, then a stop with a third still open.
    private static var finished: Message {
        var a = activity(["gmail_read", "own_calendar"])
        a.receive("tool", .init(text: nil, error: nil, name: "host.example.com", state: "running"))
        a.receive("tool", .init(text: nil, error: nil, name: "own_calendar", state: "failed"))
        a.end()
        return Message(id: "t", fromUser: false, text: "", workedMS: 21_000, steps: a.steps)
    }

    private func image(_ view: some View, width: CGFloat) throws -> NSImage {
        let renderer = ImageRenderer(content: view)
        renderer.proposedSize = ProposedViewSize(width: width, height: nil)
        renderer.scale = 2
        return try XCTUnwrap(renderer.nsImage)
    }

    func testTheRowIsOneLineInEveryStateLightAndDark() throws {
        let directory = ProcessInfo.processInfo.environment["TA_STEP_SNAPSHOTS"].map { URL(filePath: $0) }
            ?? FileManager.default.temporaryDirectory.appending(path: "ta-step-row")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        for width in [CGFloat(320), 760] {
            let one = try image(StepLineView(line: Self.states[1].1).frame(width: width), width: width).size.height
            for (name, line) in Self.states {
                let height = try image(StepLineView(line: line).frame(width: width), width: width).size.height
                XCTAssertEqual(height, one, accuracy: 0.5, "\(name) at \(width)")
            }
        }
        for scheme in [ColorScheme.light, .dark] {
            let page = VStack(alignment: .leading, spacing: 24) {
                ForEach(Self.states, id: \.0) { _, line in
                    VStack(alignment: .leading, spacing: 12) {
                        Text("Synthetic question").padding(.horizontal, 22).padding(.vertical, 14)
                            .background(Foundry.raised, in: RoundedRectangle(cornerRadius: 22))
                            .frame(maxWidth: .infinity, alignment: .trailing)
                        StepLineView(line: line)
                    }
                }
                ReplyWork(message: Self.finished, expanded: true)
            }
            .padding(24).frame(width: 760).foregroundStyle(Foundry.text).background(Foundry.canvas).environment(\.colorScheme, scheme)
            let tiff = try XCTUnwrap(image(page, width: 760).tiffRepresentation)
            let png = try XCTUnwrap(NSBitmapImageRep(data: tiff)?.representation(using: .png, properties: [:]))
            try png.write(to: directory.appending(path: "mac-\(scheme == .dark ? "dark" : "light").png"))
        }
    }
}
