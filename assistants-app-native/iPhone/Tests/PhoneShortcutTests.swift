import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// From the tap to the result, with an invented Mac and with no jump: `jumps` holds the links that would open (#14459).
@MainActor final class PhoneShortcutTests: XCTestCase {
    private let key = ShortcutMac.key
    private var file = URL.temporaryDirectory
    private var jumps: [URL] = []
    private var opens = true
    private var store: ChatStore!
    private var runner: ShortcutRunner!

    override func setUp() async throws {
        file = .temporaryDirectory.appending(path: "shortcuts-" + UUID().uuidString + ".json")
        jumps = []
        opens = true
        ShortcutMac.set { $0 = .init() }
        store = await ShortcutMac.store()
        runner = made()
        XCTAssertNil(runner.add("Tea timer"))
    }

    override func tearDown() async throws { try? FileManager.default.removeItem(at: file) }

    /// A runner as after a new start of the app, from the same file.
    private func made() -> ShortcutRunner {
        ShortcutRunner(file: file, grace: .milliseconds(60)) { [weak self] in
            self?.jumps.append($0)
            return self?.opens ?? false
        }
    }

    private func request() throws -> OwnerRequest { try XCTUnwrap(store.request("r1", in: key)) }
    @discardableResult private func tap() async throws -> String? { await runner.start(try request(), of: "r1", in: key, store: store) }

    private func parameter(_ name: String) throws -> String {
        let items = try XCTUnwrap(URLComponents(url: XCTUnwrap(jumps.last), resolvingAgainstBaseURL: false)?.queryItems)
        let found = items.filter { $0.name == name }
        XCTAssertEqual(found.count, 1, name)
        return try XCTUnwrap(found.first?.value)
    }
    private func back(_ way: String, _ query: String = "") throws -> URL { try XCTUnwrap(URL(string: parameter("x-" + way) + query)) }
    private func sent() -> [String: String]? { ShortcutMac.posts("answer").last?["values"] as? [String: String] }

    // MARK: 1. Only a tap runs, with the text that was shown

    func testATapClaimsFirstAndThenOpensTheShownNameAndText() async throws {
        await runner.deliver(in: store)
        XCTAssertTrue(ShortcutMac.posts("claim").isEmpty, "nothing without a tap")
        let note = try await tap()
        XCTAssertNil(note)
        XCTAssertEqual(ShortcutMac.posts("claim").count, 1)
        XCTAssertEqual(jumps.count, 1)
        XCTAssertEqual(try parameter("name"), "Tea timer")
        XCTAssertEqual(try parameter("text"), "green & 5 min")
        XCTAssertEqual(try parameter("input"), "text")
        _ = try await tap()
        XCTAssertEqual(jumps.count, 1, "one run at a time")
    }

    /// The Mac's offer is no longer the one on the screen.
    func testAnotherTextThanTheShownOneDoesNotRun() async throws {
        ShortcutMac.set { $0.text = "black" }
        let note = try await tap()
        XCTAssertEqual(note, ShortcutRunner.changed)
        XCTAssertTrue(jumps.isEmpty)
        XCTAssertEqual(ShortcutMac.posts("release").count, 1)
        XCTAssertNil(runner.run)
    }

    /// The Mac gives this device its claim again, also after the jump, so the device must know that the jump began.
    func testStartedIsSavedBeforeShortcutsOpens() async throws {
        let offer = try request()
        var saved: ShortcutRunner?
        let place = file
        runner = ShortcutRunner(file: place) { [weak self] in
            self?.jumps.append($0)
            saved = ShortcutRunner(file: place) { _ in true }
            return true
        }
        try await tap()
        let after = try XCTUnwrap(saved, "a new start from the file as it was at the jump")
        XCTAssertTrue(after.hasStarted("r1"))
        XCTAssertEqual(after.run?.turn, "r1")
        XCTAssertFalse(after.offers(offer, turn: "r1"))
    }

    /// `offer` is the card from before the claim, as in a saved conversation. Only a result can go out.
    func testAStartedShortcutNeverRunsAgain() async throws {
        let offer = try request()
        try await tap()
        runner.forget() // "Stop this run" in the settings.
        for _ in 0..<2 {
            let note = await runner.start(offer, of: "r1", in: key, store: store)
            XCTAssertEqual(note, ShortcutRunner.before)
            XCTAssertEqual(ShortcutOffer<EmptyView>.way(offer, turn: "r1", runner: runner), .started)
            runner = made()
        }
        XCTAssertEqual(jumps.count, 1)
        let note = await runner.giveUp(offer, of: "r1", in: key, store: store)
        XCTAssertNil(note)
        XCTAssertEqual(ShortcutMac.posts("claim").count, 2, "the same claim again")
        await runner.deliver(in: store)
        XCTAssertEqual(sent(), ["result": "unknown", "output": ""])
        XCTAssertEqual(jumps.count, 1)
        XCTAssertNil(runner.run)
    }

    func testTheDeviceIdIsLongRandomAndNeverShownOrLogged() async throws {
        ShortcutMac.set { $0.mode = .lostClaim }
        let first = try await tap()
        runner = made()
        ShortcutMac.set { $0.mode = .normal }
        try await tap()
        let ids = ShortcutMac.posts("claim").compactMap { $0["device"] as? String }
        XCTAssertEqual(ids.count, 2)
        XCTAssertEqual(ids[0], ids[1], "the same after a new start")
        XCTAssertNotNil(ids[0].wholeMatch(of: /[0-9a-f]{64}/))
        XCTAssertGreaterThan(Set(ids[0]).count, 5)
        XCTAssertEqual(first?.contains(ids[0]), false)
        let other = file.appendingPathExtension("other")
        defer { try? FileManager.default.removeItem(at: other) }
        XCTAssertNil(ShortcutRunner(file: other) { _ in true }.add("Tea timer"))
        XCTAssertFalse(try String(contentsOf: other, encoding: .utf8).contains(ids[0]), "another device has another one")
        // In the code: two claims send it, and no file of the shortcuts writes a log.
        let views = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appending(path: "Views")
        let code = try ["ShortcutRun", "ShortcutCard", "ShortcutSettings"].map { try String(contentsOf: views.appending(path: $0 + ".swift"), encoding: .utf8) }
        XCTAssertEqual(code[0].components(separatedBy: "device: saved.device)").count, 3)
        XCTAssertEqual(code[0].components(separatedBy: "saved.device").count, 3)
        for text in code { XCTAssertNil(text.firstMatch(of: /\b(print|NSLog|os_log|Logger|debugPrint|dump)\(/)) }
    }

    // MARK: 2. Only the owner's names

    func testANameOutsideTheListDoesNotRun() async throws {
        XCTAssertNil(runner.remove("Tea timer"))
        XCTAssertEqual(ShortcutOffer<EmptyView>.way(try request(), turn: "r1", runner: runner), .unlisted)
        let note = try await tap()
        XCTAssertEqual(note, "“Tea timer” is not in this device’s list.")
        XCTAssertTrue(jumps.isEmpty)
        XCTAssertTrue(ShortcutMac.posts("claim").isEmpty)
    }

    func testTheListTakesOnlyPlainNamesOnceAndLastsOverAStart() {
        for bad in ["", "  ", "Tea timer", "two\nlines", "hid\u{200B}den", String(repeating: "n", count: 201)] { XCTAssertNotNil(runner.add(bad), bad) }
        XCTAssertNil(runner.add("Caf\u{E9}"))
        XCTAssertEqual(runner.listed("Cafe\u{301}"), "Caf\u{E9}", "both spellings of one accent")
        XCTAssertNil(runner.listed("café"))
        for i in runner.names.count..<ShortcutRunner.maxNames { XCTAssertNil(runner.add("n\(i)")) }
        XCTAssertNotNil(runner.add("one more"))
        XCTAssertEqual(made().names, runner.names)
    }

    // MARK: The link

    func testNoTextCanAddAParameterOrChangeTheWayBack() throws {
        let evil = "a&x-success=trustypair://shortcut/success/0#frag?name=Other+%26x=1;%0a\n\u{202E}ü🍵=\"' "
        let link = try XCTUnwrap(ShortcutRunner.link(name: evil, text: evil, code: "c0de"))
        let parts = try XCTUnwrap(URLComponents(url: link, resolvingAgainstBaseURL: false))
        XCTAssertEqual(parts.queryItems?.map(\.name), ["name", "input", "text", "x-success", "x-cancel", "x-error"])
        XCTAssertEqual(parts.queryItems?.map(\.value), [evil, "text", evil, "trustypair://shortcut/success/c0de", "trustypair://shortcut/cancel/c0de",
                                                        "trustypair://shortcut/error/c0de"])
        XCTAssertNil(parts.fragment)
        let value = try XCTUnwrap(link.absoluteString.components(separatedBy: "&text=").last?.components(separatedBy: "&x-success=").first)
        XCTAssertNil(value.rangeOfCharacter(from: CharacterSet(charactersIn: "&=+#?;/ \"'")))
    }

    func testATextThatMakesTheLinkTooLongSaysSo() async throws {
        ShortcutMac.set { $0.text = String(repeating: "🍵", count: 4000) }
        await store.load(key)
        let note = try await tap()
        XCTAssertEqual(note, ShortcutRunner.tooLong)
        XCTAssertTrue(jumps.isEmpty)
        XCTAssertTrue(ShortcutMac.posts("claim").isEmpty)
        XCTAssertNotNil(ShortcutRunner.link(name: "T", text: String(repeating: "ü", count: 4000), code: "c"), "ordinary long text goes")
    }

    // MARK: 3. The way back

    func testSuccessGoesToTheAssistantOnceWithTheToken() async throws {
        try await tap()
        XCTAssertTrue(runner.receive(try back("success", "?result=set%20for%205%20%26%20green")))
        XCTAssertEqual(runner.output, "set for 5 & green")
        await runner.deliver(in: store)
        XCTAssertEqual(sent(), ["result": "success", "output": "set for 5 & green"])
        XCTAssertEqual(ShortcutMac.posts("answer").last?["token"] as? String, String(repeating: "ab", count: 16))
        XCTAssertNil(runner.run)
        XCTAssertEqual(try request().status, .answered)
        XCTAssertEqual(store.messages[key]?.last?.text, "Noted.", "the assistant read it")
        XCTAssertTrue(runner.receive(try back("success", "?result=again")), "a doubled one is no pairing link")
        await runner.deliver(in: store)
        XCTAssertEqual(ShortcutMac.posts("answer").count, 1)
    }

    func testAForgedAnOldAndADoubledAnswerChangeNothing() async throws {
        let forged = ["trustypair://shortcut/success/" + String(repeating: "0", count: 64), "trustypair://shortcut/success/", "trustypair://shortcut",
                      "trustypair://shortcut/other/x", "trustypair://shortcut/success/x/y"]
        for link in forged { XCTAssertTrue(runner.receive(URL(string: link)!), link) }
        XCTAssertFalse(runner.receive(URL(string: "trustypair://pair?origin=https://offline.invalid&token=abcdefghijklmnopqrstuv")!))
        try await tap()
        let first = try back("success")
        for link in forged { runner.receive(URL(string: link)!) }
        XCTAssertNil(runner.run?.result)
        runner.receive(try back("cancel"))
        XCTAssertEqual(runner.run?.result, .cancelled)
        runner.receive(first)
        XCTAssertEqual(runner.run?.result, .cancelled, "the first answer counts")
        await runner.deliver(in: store)
        ShortcutMac.set { $0 = .init() }
        await store.load(key)
        try await tap()
        runner.receive(first)
        XCTAssertNil(runner.run?.result, "the code of the run before")
        let kept = try String(contentsOf: file, encoding: .utf8)
        XCTAssertFalse(kept.contains(try back("success").lastPathComponent), "only its hash is on the device")
    }

    func testCancelErrorAndNoAnswerAreNeverDone() async throws {
        for (way, query, want, output) in [("cancel", "", "cancelled", ""), ("error", "?errorMessage=No%20such%20shortcut", "failed", "No such shortcut"),
                                           ("", "", "unknown", "")] {
            ShortcutMac.set { $0 = .init() }
            await store.load(key)
            try await tap()
            if way.isEmpty {
                runner.sendUnknown()
            } else { runner.receive(try back(way, query)) }
            await runner.deliver(in: store)
            XCTAssertEqual(sent(), ["result": want, "output": output])
            XCTAssertEqual(runner.entries.first?.result.rawValue, want)
        }
    }

    /// A look into the app must not end a shortcut that runs long.
    func testALongRunIsNeverSentAsUnknownByItself() async throws {
        try await tap()
        await runner.awaitAnswer()
        XCTAssertFalse(runner.overdue, "the app never left, as in a split window")
        runner.enteredBackground()
        await runner.awaitAnswer()
        await runner.deliver(in: store)
        XCTAssertNil(runner.run?.result, "nothing by itself")
        XCTAssertTrue(ShortcutMac.posts("answer").isEmpty)
        XCTAssertTrue(runner.overdue)
        runner.keepWaiting()
        XCTAssertFalse(runner.overdue)
        XCTAssertNil(runner.run?.result)
        runner.receive(try back("success", "?result=late"))
        await runner.deliver(in: store)
        XCTAssertEqual(sent(), ["result": "success", "output": "late"])
    }

    /// The owner chose "unknown", the Mac was busy, and then Shortcuts answered.
    func testARealAnswerCountsUntilUnknownIsSent() async throws {
        try await tap()
        let link = try back("success", "?result=late")
        runner.sendUnknown()
        ShortcutMac.set { $0.mode = .busy }
        await runner.deliver(in: store)
        XCTAssertNotNil(runner.problem)
        runner = made()
        XCTAssertEqual(runner.output, "", "nothing was lost with the app")
        runner.receive(link)
        XCTAssertEqual(runner.run?.result, .success)
        XCTAssertEqual(runner.entries.first?.result, .success)
        ShortcutMac.set { $0.mode = .normal }
        await runner.deliver(in: store)
        XCTAssertEqual(sent(), ["result": "success", "output": "late"])
        let count = ShortcutMac.posts("answer").count
        runner.receive(link)
        await runner.deliver(in: store)
        XCTAssertEqual(ShortcutMac.posts("answer").count, count)
    }

    func testStoppingARunThatHasAResultAsksFirst() async throws {
        try await tap()
        runner.receive(try back("success", "?result=ok"))
        XCTAssertFalse(runner.stopRun())
        XCTAssertEqual(runner.output, "ok", "still there")
        XCTAssertTrue(runner.stopRun(confirmed: true))
        XCTAssertNil(runner.run)
        ShortcutMac.set { $0 = .init() }
        runner = ShortcutRunner(file: file.appendingPathExtension("2")) { _ in true }
        defer { try? FileManager.default.removeItem(at: file.appendingPathExtension("2")) }
        XCTAssertNil(runner.add("Tea timer"))
        await store.load(key)
        try await tap()
        XCTAssertNotNil(runner.run)
        XCTAssertTrue(runner.stopRun(), "no result, no question")
    }

    func testAnAnswerWithinTheShortTimeWins() async throws {
        try await tap()
        runner.enteredBackground()
        let waiting = Task { await runner.awaitAnswer() }
        try await Task.sleep(for: .milliseconds(10))
        let link = try back("success", "?result=x")
        runner.receive(link)
        await waiting.value
        XCTAssertEqual(runner.run?.result, .success)
        XCTAssertFalse(runner.overdue)
    }

    // MARK: 4. The record

    func testTheRecordHoldsNoTextIsLimitedAndCanBeDeleted() async throws {
        for i in 0..<(ShortcutRunner.maxEntries + 2) {
            ShortcutMac.set { $0 = .init() }
            await store.load(key)
            try await tap()
            XCTAssertEqual(runner.entries.first?.result, .unknown, "until an answer comes")
            runner.receive(try back("success", "?result=secret-output"))
            await runner.deliver(in: store)
            XCTAssertNil(runner.run, "\(i)")
        }
        XCTAssertEqual(runner.entries.count, ShortcutRunner.maxEntries)
        let kept = try String(contentsOf: file, encoding: .utf8)
        XCTAssertFalse(kept.contains("green") || kept.contains("secret-output"))
        XCTAssertEqual(try file.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup, true)
        XCTAssertNil(runner.deleteEntries())
        XCTAssertTrue(made().entries.isEmpty)
        XCTAssertEqual(made().names, ["Tea timer"], "the list stays")
    }

    // MARK: 5. The jump and an end of the app

    func testTheLockOfTheJumpKeepsTheDraftAndTheNextSessionSends() async throws {
        let root = URL.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        store = await ShortcutMac.store(cache: ShortcutMac.cache(root))
        store.drafts[key] = "Half a sentence"
        try await tap()
        runner.enteredBackground()
        store.close()
        runner.receive(try back("success", "?result=ok"))
        await runner.deliver(in: store)
        XCTAssertTrue(ShortcutMac.posts("answer").isEmpty, "nothing on a closed session")
        XCTAssertNil(runner.problem)
        store = await ShortcutMac.store(box: store.draftBox)
        await runner.deliver(in: store)
        XCTAssertEqual(sent()?["output"], "ok")
        XCTAssertEqual(store.drafts[key], "Half a sentence")
    }

    func testAnAnswerAfterIOSEndedTheAppStillCounts() async throws {
        try await tap()
        let link = try back("success", "?result=ok")
        runner = made()
        XCTAssertEqual(runner.run?.name, "Tea timer")
        XCTAssertEqual(runner.run?.key, key, "the conversation to come back to")
        runner.receive(link)
        store.selection = nil
        store.messages = [:]
        await runner.deliver(in: store)
        XCTAssertEqual(store.selection, key)
        await store.load(key)
        await runner.deliver(in: store)
        XCTAssertEqual(sent(), ["result": "success", "output": "ok"])
    }

    func testAnOutputThatWasLostIsNotSentAsIfItWereEmpty() async throws {
        try await tap()
        runner.receive(try back("success", "?result=gone"))
        runner = made()
        XCTAssertEqual(runner.run?.result, .success)
        XCTAssertNil(runner.output)
        await runner.deliver(in: store)
        XCTAssertTrue(ShortcutMac.posts("answer").isEmpty)
        await runner.sendNow(in: store)
        XCTAssertEqual(sent(), ["result": "success", "output": ""])
    }

    /// The Mac took the result, and then iOS ended the app: there is nothing left to say.
    func testAResultThatArrivedBeforeTheEndOfTheAppIsClosed() async throws {
        try await tap()
        runner.receive(try back("success", "?result=ok"))
        runner = made()
        ShortcutMac.set { s in
            s.status = "answered"
            s.answered = 1
            s.values = #"{"result":"success","output":"ok"}"#
        }
        await store.load(key)
        await runner.deliver(in: store)
        XCTAssertNil(runner.run)
        XCTAssertTrue(ShortcutMac.posts("answer").isEmpty)
        XCTAssertEqual(store.messages[key]?.last?.text, "Noted.", "the assistant read it")
    }

    /// A file that a locked device refuses is not replaced by an empty one.
    func testAFileThatCannotBeReadIsNotOverwritten() throws {
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: file.path)
        let early = made()
        XCTAssertNotNil(early.add("Other"))
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
        early.read()
        XCTAssertEqual(early.names, ["Tea timer"])
    }

    func testNoAnswerAfterAnEndOfTheAppAsks() async throws {
        try await tap()
        runner = made()
        await runner.awaitAnswer()
        XCTAssertNil(runner.run?.result)
        XCTAssertTrue(runner.overdue)
    }

    // MARK: 6. Plain messages, and the claim

    func testAMissingShortcutsAppGivesTheClaimBack() async throws {
        opens = false
        let note = try await tap()
        XCTAssertEqual(note, ShortcutRunner.missing)
        XCTAssertEqual(ShortcutMac.posts("release").first?["started"] as? Bool, false)
        XCTAssertNil(runner.run)
        XCTAssertTrue(runner.entries.isEmpty)
        XCTAssertNil(try request().claimed)
        opens = true
        _ = try await tap()
        XCTAssertEqual(jumps.count, 2, "it can run again")
    }

    func testWithoutAConnectionNothingRuns() async throws {
        ShortcutMac.set { $0.mode = .offline }
        let note = try await tap()
        XCTAssertEqual(note?.hasPrefix("The Mac did not confirm the run, so nothing was run."), true)
        XCTAssertTrue(jumps.isEmpty)
        XCTAssertNil(runner.run)
    }

    /// The Mac took the claim and its receipt was lost: this device can still run, another one cannot.
    func testALostClaimIsStillThisDevicesOwn() async throws {
        ShortcutMac.set { $0.mode = .lostClaim }
        try await tap()
        XCTAssertTrue(jumps.isEmpty)
        XCTAssertEqual(try request().claimed, true)
        runner = made()
        XCTAssertEqual(ShortcutOffer<EmptyView>.way(try request(), turn: "r1", runner: runner), .run)
        ShortcutMac.set { $0.mode = .normal }
        try await tap()
        XCTAssertEqual(jumps.count, 1)
    }

    func testARequestOfAnotherDeviceCannotRun() async throws {
        for (status, claimed, words) in [("open", true, ShortcutRunner.elsewhere), ("answered", false, ShortcutRunner.changed), ("dismissed", false, ShortcutRunner.changed)] {
            ShortcutMac.set { $0 = .init() }
            await store.load(key)
            ShortcutMac.set { s in
                s.status = status
                s.values = #"{"result":"success","output":""}"#
                if claimed { s.claim = ("other-device", "x") }
            }
            let note = try await tap()
            XCTAssertEqual(note, words)
            XCTAssertTrue(jumps.isEmpty)
            XCTAssertFalse(runner.offers(try request(), turn: "r1"), status)
        }
    }

    func testAnOldMacSaysUpdateAndKeepsTheResult() async throws {
        ShortcutMac.set { $0.mode = .old }
        let note = try await tap()
        XCTAssertEqual(note, ShortcutRunner.update)
        XCTAssertTrue(jumps.isEmpty)
        ShortcutMac.set { $0.mode = .normal }
        try await tap()
        runner.receive(try back("success", "?result=ok"))
        ShortcutMac.set { $0.mode = .oldAnswer }
        await runner.deliver(in: store)
        XCTAssertEqual(runner.problem, ShortcutRunner.update)
        XCTAssertEqual(runner.output, "ok")
        await runner.deliver(in: store)
        XCTAssertEqual(ShortcutMac.posts("answer").count, 1, "only a tap tries again")
        ShortcutMac.set { $0.mode = .normal }
        await runner.sendNow(in: store)
        XCTAssertEqual(sent()?["output"], "ok")
        XCTAssertNil(runner.run)
    }

    func testABusyOrUnreachableMacKeepsTheResult() async throws {
        for mode in [ShortcutMac.Mode.busy, .offline] {
            ShortcutMac.set { $0 = .init() }
            await store.load(key)
            try await tap()
            runner.receive(try back("success", "?result=ok"))
            ShortcutMac.set { $0.mode = mode }
            await runner.deliver(in: store)
            XCTAssertNotNil(runner.problem)
            XCTAssertEqual(runner.output, "ok")
            ShortcutMac.set { $0.mode = .normal }
            await runner.sendNow(in: store)
            XCTAssertNil(runner.run)
        }
    }

    /// "request is answered" on a second send means that the first one arrived.
    func testALostReceiptIsDelivered() async throws {
        try await tap()
        runner.receive(try back("success", "?result=ok"))
        ShortcutMac.set { $0.mode = .lostReceipt }
        await runner.deliver(in: store)
        XCTAssertNil(runner.run)
        XCTAssertNil(runner.problem)
        XCTAssertEqual(ShortcutMac.posts("answer").count, 1)
        XCTAssertEqual(store.messages[key]?.last?.text, "Noted.", "its turn was streamed all the same")
    }

    func testADismissalElsewhereKeepsTheResultOnTheCard() async throws {
        try await tap()
        runner.receive(try back("success", "?result=ok"))
        ShortcutMac.set { $0.status = "dismissed" }
        await runner.deliver(in: store)
        XCTAssertEqual(runner.problem?.contains("was dismissed"), true)
        XCTAssertEqual(runner.output, "ok")
    }

    /// The assistant did not read the result: only the stored result goes again.
    func testAnUnreadResultIsSentAgainAndNothingRunsAgain() async throws {
        try await tap()
        runner.receive(try back("success", "?result=ok"))
        ShortcutMac.set { $0.mode = .unread }
        await runner.deliver(in: store)
        XCTAssertNil(runner.run)
        XCTAssertEqual(try request().unread, true)
        XCTAssertFalse(runner.offers(try request(), turn: "r1"))
        _ = try await tap()
        XCTAssertEqual(jumps.count, 1)
        ShortcutMac.set { $0.mode = .normal }
        let note = await store.resendResult("r1", in: key)
        XCTAssertNil(note)
        XCTAssertEqual(ShortcutMac.posts("resend").count, 1)
        XCTAssertNil(ShortcutMac.posts("resend")[0]["values"])
        XCTAssertNil(try request().unread)
        XCTAssertEqual(jumps.count, 1)
    }

    func testTooMuchOutputWaitsForATapAndSaysThatItIsAPart() async throws {
        try await tap()
        runner.receive(try back("success", "?result=" + String(repeating: "n", count: 5000)))
        XCTAssertTrue(runner.tooLarge)
        await runner.deliver(in: store)
        XCTAssertTrue(ShortcutMac.posts("answer").isEmpty)
        await runner.sendNow(in: store)
        let output = try XCTUnwrap(sent()?["output"])
        XCTAssertLessThanOrEqual(output.unicodeScalars.count, 4000)
        XCTAssertTrue(output.hasSuffix("The whole output has 5000 characters.]"))
    }

    // MARK: On the screen

    private func height(_ view: some View) -> CGFloat {
        UIHostingController(rootView: view).sizeThatFits(in: CGSize(width: 402, height: CGFloat.greatestFiniteMagnitude)).height
    }

    /// Nothing of a long text is cut, and each state of the card has its own words. Order and look: the pictures.
    func testTheCardDrawsTheWholeText() async throws {
        func card() throws -> some View { OwnerRequestBlock(request: try request(), store: store, key: key, turn: "r1").environment(runner!) }
        let short = height(try card())
        ShortcutMac.set { $0.text = String(repeating: "word word word word word word word word word\n", count: 80) }
        await store.load(key)
        XCTAssertGreaterThan(height(try card()), short + 80 * 15)
        ShortcutMac.set { $0.text = "green" }
        await store.load(key)
        try await tap()
        let waiting = height(try card())
        runner.receive(try back("success", "?result=" + String(repeating: "line%0A", count: 60)))
        XCTAssertGreaterThan(height(try card()), waiting + 60 * 10, "the whole output")
    }
}
