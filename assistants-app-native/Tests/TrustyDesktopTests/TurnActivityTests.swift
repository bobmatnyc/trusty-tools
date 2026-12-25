import XCTest
@testable import TrustyDesktop

final class TurnActivityTests: XCTestCase {
    private func send(_ a: inout TurnActivity, _ kind: String, _ state: String?, _ name: String? = nil,
                      text: String? = "private", at now: ContinuousClock.Instant = .now) {
        a.receive(kind, .init(text: text, error: nil, name: name, state: state), at: now)
    }

    func testStream() {
        var a = TurnActivity()
        send(&a, "connected", nil)
        send(&a, "progress", "dispatched")
        send(&a, "keepalive", nil)
        XCTAssertEqual(a.status, "With the assistant")
        XCTAssertTrue(a.steps.isEmpty)
        send(&a, "inference", "running")
        XCTAssertEqual(a.status, "Thinking…")
        send(&a, "inference", "done")
        send(&a, "tool", "running", "gmail_search")
        XCTAssertEqual(a.status, "Using Gmail")
        send(&a, "tool", "done", "gmail_search")
        send(&a, "tool", "failed", "/private/path")
        send(&a, "handoff", nil)
        send(&a, "chunk", nil)
        XCTAssertEqual(a.status, "Writing the reply")
        XCTAssertEqual(a.steps.compactMap(\.activityDetail), ["Model call", "Gmail", "Tool call failed", "Handed off work"])
        XCTAssertNil(TurnStep(kind: "text", text: "private").activityDetail)
        XCTAssertEqual(TurnStep(kind: "inference", ms: 62500).activityDetail, "Model call · 1m 2s")
    }

    /// #14098: "Thinking…" starts at the model start, never at dispatch; a tool start
    /// replaces it with the tool's label; the next model call brings it back; the
    /// reply text clears it. Each live step carries its own start for the clock.
    func testThinkingThenToolThenThinkingThenClear() {
        var a = TurnActivity()
        let t0 = ContinuousClock.now
        send(&a, "progress", "dispatched", at: t0)
        send(&a, "keepalive", nil, at: t0)
        XCTAssertNil(a.live, "no Thinking and no clock before a real model start")
        send(&a, "inference", "running", at: t0 + .seconds(2))
        XCTAssertEqual(a.live, LiveStep(kind: .thinking, label: "Thinking…", start: t0 + .seconds(2)))
        send(&a, "inference", "done", at: t0 + .seconds(3))
        XCTAssertNil(a.live, "the clock stops with its step")
        send(&a, "tool", "running", "mcp__gworkspace__gmail_search", at: t0 + .seconds(4))
        XCTAssertEqual(a.live, LiveStep(kind: .tool, label: "Using Gmail", start: t0 + .seconds(4)))
        send(&a, "tool", "done", "mcp__gworkspace__gmail_search", at: t0 + .seconds(5))
        send(&a, "inference", "running", at: t0 + .seconds(6))
        XCTAssertEqual(a.live?.kind, .thinking)
        XCTAssertEqual(a.live?.start, t0 + .seconds(6))
        XCTAssertFalse(a.answering)
        send(&a, "chunk", nil, text: "The answer", at: t0 + .seconds(7))
        XCTAssertNil(a.live)
        XCTAssertTrue(a.answering)
    }

    /// #14098: a failure or the end of the stream clears the live step.
    func testFailureAndDoneClearTheLiveStep() {
        for end in ["failure", "done"] {
            var a = TurnActivity()
            send(&a, "tool", "running", "web_search")
            XCTAssertNotNil(a.live)
            send(&a, end, nil)
            XCTAssertNil(a.live, end)
        }
    }

    /// #14098: the MCP prefix never reaches a label, and an unknown tool is "Tool call".
    func testMCPPrefixIsStripped() {
        XCTAssertEqual(TurnStep.bareToolName("mcp__gworkspace__gmail_search"), "gmail_search")
        XCTAssertEqual(TurnStep.bareToolName("gmail_search"), "gmail_search")
        XCTAssertEqual(TurnStep(kind: "tool", name: "mcp__slack__slack_search").activityTitle, "Slack")
        XCTAssertEqual(TurnStep(kind: "tool", name: "mcp__x__unknown").activityTitle, "Tool call")
    }

    /// #14098: the dots move one step per phase; under Reduce Motion the text stands still.
    func testThinkingEllipsisMovesGentlyAndStandsStillUnderReduceMotion() {
        XCTAssertEqual((0..<4).map { LiveStep.thinking(phase: $0, reduceMotion: false) },
                       ["Thinking.", "Thinking..", "Thinking...", "Thinking."])
        XCTAssertEqual(Set((0..<4).map { LiveStep.thinking(phase: $0, reduceMotion: true) }), ["Thinking…"])
    }
}
