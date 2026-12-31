import XCTest
@testable import TrustyDesktop

final class ReplyFeedbackTests: XCTestCase {
    func testSavedRatingBelongsOnlyToReply() throws {
        let data = Data(#"{"turn_id":"a","text":"q","reply":"r","state":"done","feedback":"down"}"#.utf8)
        let rows = try JSONDecoder().decode(SavedTurn.self, from: data).messages
        XCTAssertNil(rows.first?.feedback)
        XCTAssertEqual(rows.last?.feedback, .down)
        XCTAssertNil(ReplyRating.down.toggled(from: rows.last?.feedback))
        XCTAssertEqual(ReplyRating.up.toggled(from: rows.last?.feedback), .up)
    }

    func testRejectWrongReceipt() {
        let key = ThreadKey(assistant: "one", thread: "t")
        let receipt = FeedbackReceipt(assistant: "one", thread_id: "t", turn_id: "r", feedback: "up")
        XCTAssertTrue(receipt.matches(key, turn: "r", rating: .up))
        XCTAssertFalse(receipt.matches(key, turn: "r", rating: nil))
        XCTAssertFalse(receipt.matches(key, turn: "other", rating: .up))
        XCTAssertFalse(receipt.matches(ThreadKey(assistant: "two", thread: "t"), turn: "r", rating: .up))
    }
}
