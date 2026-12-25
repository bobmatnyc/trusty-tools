import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Why: the live row must stay one line on an iPhone and an iPad, also with large text (#14098).
/// What: draws the row under a synthetic prompt at each width, light and dark, writes PNGs to
/// `TA_STEP_SNAPSHOTS` or the temporary directory, and compares its height with a one-step row's.
@MainActor final class StepRowSnapshotTests: XCTestCase {
    private static func line(_ names: [String], last: String = "running") -> StepLine {
        var a = TurnActivity()
        for (i, name) in names.enumerated() {
            let kind = name == "think" ? "inference" : "tool"
            a.receive(kind, .init(text: nil, error: nil, name: name, state: "running"))
            let end = i < names.count - 1 ? (name == "get_weather" ? "failed" : "done") : last
            if end != "running" { a.receive(kind, .init(text: nil, error: nil, name: name, state: end)) }
        }
        return StepLine(a, status: "", stopping: false)
    }

    private static let many = Array(repeating: ["think", "gmail_search", "gmail_read", "own_calendar", "get_weather", "slack_search"], count: 5)
        .flatMap { $0 } + ["search_drive_files"]

    private static let states: [(String, StepLine)] = [
        ("no events", StepLine(TurnActivity(), status: "With the assistant", stopping: false)),
        ("thinking", line(["think"])),
        ("few", line(["think", "gmail_search", "gmail_read"])),
        ("many", line(many)),
        ("calendar", line(["think", "own_calendar"])),
        ("unknown", line(["think", "list_open_orders"])),
        ("failed", line(["think", "gmail_read"], last: "failed")),
    ]

    private struct Case {
        let name: String
        let width: CGFloat
        let inset: CGFloat
        var size = DynamicTypeSize.large
    }

    private func image(_ view: some View, width: CGFloat) throws -> UIImage {
        let renderer = ImageRenderer(content: view)
        renderer.proposedSize = ProposedViewSize(width: width, height: nil)
        renderer.scale = 2
        return try XCTUnwrap(renderer.uiImage)
    }

    func testTheRowIsOneLineOnPhoneAndIPadLightDarkAndWithLargeText() throws {
        let directory = ProcessInfo.processInfo.environment["TA_STEP_SNAPSHOTS"].map { URL(filePath: $0) }
            ?? FileManager.default.temporaryDirectory.appending(path: "ta-step-row")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let cases = [
            Case(name: "iphone-390", width: 390, inset: TranscriptGutter.width(for: 390)),
            Case(name: "iphone-320", width: 320, inset: TranscriptGutter.width(for: 320)),
            Case(name: "iphone-390-large-text", width: 390, inset: TranscriptGutter.width(for: 390), size: .accessibility3),
            Case(name: "ipad-820", width: 820, inset: 64),
        ]
        for item in cases {
            let inner = item.width - 2 * item.inset
            func height(_ line: StepLine) throws -> CGFloat {
                try image(StepLineView(line: line).frame(width: inner).dynamicTypeSize(item.size), width: inner).size.height
            }
            let one = try height(Self.states[1].1)
            for (name, line) in Self.states {
                // Icons differ a little in height; a second line would add far more than a quarter.
                XCTAssertLessThan(try height(line), one * 1.25, "\(item.name): \(name)")
            }
            for scheme in [ColorScheme.light, .dark] {
                let page = VStack(alignment: .leading, spacing: 24) {
                    ForEach(Self.states, id: \.0) { _, line in
                        PhoneMessage(message: Message(id: "q", fromUser: true, text: "Synthetic question"),
                                     streaming: false, canBranch: false, branch: {})
                        StepLineView(line: line)
                    }
                }
                .padding(.horizontal, item.inset).padding(.vertical, 24).frame(width: item.width)
                .foregroundStyle(Foundry.text).background(Foundry.canvas)
                .environment(\.colorScheme, scheme).dynamicTypeSize(item.size)
                let png = try XCTUnwrap(image(page, width: item.width).pngData())
                try png.write(to: directory.appending(path: "\(item.name)-\(scheme == .dark ? "dark" : "light").png"))
            }
        }
    }
}
