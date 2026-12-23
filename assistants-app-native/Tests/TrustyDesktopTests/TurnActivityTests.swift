import XCTest
@testable import TrustyDesktop

final class TurnActivityTests: XCTestCase {
    func testStream() {
        var a = TurnActivity()
        func send(_ kind: String, _ state: String?, _ name: String? = nil) {
            a.receive(kind, .init(text: "private", error: nil, name: name, state: state))
        }
        send("connected", nil)
        send("progress", "dispatched")
        send("keepalive", nil)
        XCTAssertEqual(a.status, "With the assistant")
        XCTAssertTrue(a.steps.isEmpty)
        send("inference", "running")
        XCTAssertEqual(a.status, "Calling the model")
        send("inference", "done")
        send("tool", "running", "gmail_search")
        XCTAssertEqual(a.status, "Using Gmail")
        send("tool", "done", "gmail_search")
        send("tool", "failed", "/private/path")
        send("handoff", nil)
        send("chunk", nil)
        XCTAssertEqual(a.status, "Writing the reply")
        XCTAssertEqual(a.steps.compactMap(\.activityDetail), ["Model call", "Gmail", "Tool call failed", "Handed off work"])
        XCTAssertNil(TurnStep(kind: "text", text: "private").activityDetail)
        XCTAssertEqual(TurnStep(kind: "inference", ms: 62500).activityDetail, "Model call · 1m 2s")
    }
}
