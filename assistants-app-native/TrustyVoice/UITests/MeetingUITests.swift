import XCTest

/// Why: only a running app shows that the notice, the recording, the files and the list work together.
/// What: one flow on a fresh install, with the simulator's microphone, in English. It cannot judge what is heard.
@MainActor
final class MeetingUITests: XCTestCase {
    private lazy var app = XCUIApplication()
    private lazy var springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")

    func testAMeetingFromTheNoticeToItsDeletion() {
        continueAfterFailure = false

        openMeetings()
        XCTAssert(text("No recordings.").exists, "this test needs a fresh install")
        button("Record a meeting").tap()
        let notice = app.alerts.firstMatch
        XCTAssert(notice.waitForExistence(timeout: 10), "no notice; this test needs a fresh install")
        let texts = notice.staticTexts.allElementsBoundByIndex.map { $0.label }
        XCTAssert(texts.contains("You are about to record other people"), "\(texts)")
        XCTAssert(texts.contains("Tell everyone that you are recording, and record only if they agree. The audio stays on this device until you delete it."), "\(texts)")
        XCTAssert(notice.buttons["I understand, record"].exists)

        notice.buttons["Cancel"].tap()
        waitUntil("the notice closes") { !notice.exists }
        XCTAssert(button("Record a meeting").exists, "it is hidden while a meeting is recorded")
        XCTAssertFalse(meetingBar.exists)
        XCTAssert(text("No recordings.").exists)

        button("Record a meeting").tap()
        XCTAssert(notice.waitForExistence(timeout: 10), "Cancel must not count as a confirmation")
        notice.buttons["I understand, record"].tap()
        // Long enough to see it playing later.
        waitForSound(seconds: 5)
        let runningState = meetingBar.label
        stopRecording()
        XCTAssertEqual(buttons("Play").count, 1, "one recording, so the cancelled start left none")

        relaunch()
        waitUntil("the recording is listed again") { buttons("Play").count == 1 }
        button("Play").tap()
        XCTAssert(button("Stop playing").waitForExistence(timeout: 5), "it does not play")
        waitUntil("it plays to its end", timeout: 60) { button("Play").exists }
        XCTAssertEqual(messages, [])

        // The question has a button with the same label as the one in the row.
        let inRow = button("Delete").frame
        button("Delete").tap()
        XCTAssert(text("Delete this recording?").waitForExistence(timeout: 10))
        var confirm: XCUIElement?
        waitUntil("the question can be answered") {
            confirm = buttons("Delete").allElementsBoundByIndex.first { $0.frame != inRow && $0.isHittable }
            return confirm != nil
        }
        confirm?.tap()
        waitUntil("the recording is gone") { text("No recordings.").exists && !button("Play").exists }

        relaunch()
        button("Record a meeting").tap()
        waitForSound(seconds: 1)
        XCTAssertFalse(notice.exists, "the notice is asked once")
        // The list is empty until the files are read, so only a new recording proves that the deleted one is gone.
        stopRecording()
        XCTAssertEqual(buttons("Play").count, 1, "only the new recording")

        // Last, so that a simulator whose microphone delivers only silence still runs all of the above.
        XCTAssert(runningState.contains("Recording the meeting"), "the bar showed: \(runningState)")
    }

    // MARK: Steps

    private func openMeetings() {
        app.launch()
        let tab = button("Meetings") // An iPad has no bottom tab bar.
        XCTAssert(tab.waitForExistence(timeout: 30))
        tab.tap()
        waitUntil("a meeting can be recorded") {
            button("Record a meeting").exists && button("Record a meeting").isEnabled
        }
    }

    private func relaunch() {
        app.terminate()
        openMeetings()
    }

    /// Waits until the files hold so much sound. Answers the microphone question if iOS asks it.
    private func waitForSound(seconds: Int) {
        waitUntil("\(seconds) s are recorded", timeout: 60) {
            for title in ["Allow", "OK"] where springboard.alerts.buttons[title].exists {
                springboard.alerts.buttons[title].tap()
            }
            guard meetingBar.exists else { return false }
            // Such as "Recording the meeting, Recorded: 0:00:05".
            let parts = meetingBar.label.components(separatedBy: "Recorded: ").last?.split(separator: ":") ?? []
            return parts.compactMap { Int($0) }.reduce(0) { $0 * 60 + $1 } >= seconds
        }
    }

    private func stopRecording() {
        button("Stop the recording").tap()
        waitUntil("the recording is listed") { !meetingBar.exists && button("Play").exists }
    }

    // MARK: Elements

    /// The state and the time, while a meeting is recorded.
    private var meetingBar: XCUIElement {
        app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS 'Recorded: '")).firstMatch
    }

    /// Everything that the app reports to the user.
    private var messages: [String] {
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Dismiss: '"))
            .allElementsBoundByIndex.map { $0.label }
    }

    private func text(_ label: String) -> XCUIElement { app.staticTexts[label].firstMatch }

    private func button(_ label: String) -> XCUIElement { buttons(label).firstMatch }

    private func buttons(_ label: String) -> XCUIElementQuery {
        app.buttons.matching(NSPredicate(format: "label == %@", label))
    }

    private func waitUntil(_ what: String, timeout: TimeInterval = 15, file: StaticString = #filePath,
                           line: UInt = #line, _ condition: () -> Bool) {
        let end = Date(timeIntervalSinceNow: timeout)
        while !condition() {
            guard Date() < end else { return XCTFail("Not in time: \(what)", file: file, line: line) }
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.1))
        }
    }
}
