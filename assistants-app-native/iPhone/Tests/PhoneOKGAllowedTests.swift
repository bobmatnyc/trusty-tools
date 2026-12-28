import XCTest
@testable import Trusty

/// Why: the Explorer offers only the assistants whose switch for this device is on at the Mac (#14438).
/// What: which answers of the gateway count as on or off, and what the page says about the check. The stub gateway is `OKGMac`.
/// Test: this file.
@MainActor final class PhoneOKGAllowedTests: XCTestCase {
    override func setUp() async throws { OKGMac.reset() }

    /// #14438: the Explorer offers what this returns.
    func testOnlyAssistantsTheMacAllowsAreOffered() async throws {
        let names = ["sample", "second", "has.dot", "third"], api = PhoneOKGTests.api()
        let gateway: @Sendable (Set<String>) -> OKGMac.Answer = { on in
            { request in on.contains { request.path.contains("/\($0)/") } ? OKGMac.refusal(400, "invalid_input") : OKGMac.refusal(403, "okg_off") }
        }
        for (on, offered) in [(["third", "sample"], ["sample", "third"]), ([], [])] as [(Set<String>, [String])] {
            OKGMac.reset(gateway(on))
            let found = try await api.allowedOKG(names)
            XCTAssertEqual(found, offered)
            XCTAssertEqual(OKGMac.requests.map(\.path), ["sample", "second", "third"].map { "/api/console/assistants/\($0)/okg/show" })
            XCTAssertEqual(Set(OKGMac.requests.map(\.raw)), ["{}"], "a request that reads nothing")
        }
    }

    /// #14438: only the two answers of the gateway to an empty `show` count.
    func testAnyOtherAnswerTellsNothingAboutTheSwitch() async throws {
        let shown = OKGMac.shown(.init(path: "/api/console/assistants/sample/okg/show", fields: [:], raw: "{}", headers: [:]), OKGMac.river, text: "x")
        let answers: [(answer: (status: Int, body: String), problem: OKGProblem)] = [
            ((200, "<html>portal</html>"), .unexpected), (shown, .unexpected), ((200, #"{"kind":"invalid_input"}"#), .unexpected),
            ((200, #"{"kind":"okg_off"}"#), .unexpected), ((500, #"{"kind":"okg_off"}"#), .unexpected), (OKGMac.refusal(400, nil), .unavailable),
            (OKGMac.refusal(403, nil), .unavailable), (OKGMac.refusal(503, "unavailable"), .unavailable), (OKGMac.refusal(401, nil), .session),
            (OKGMac.refusal(404, nil), .outdated), ((0, ""), .unreachable)]
        for (answer, problem) in answers {
            OKGMac.reset(exact: true) { _ in answer }
            do {
                let found = try await PhoneOKGTests.api().allowedOKG(["sample"])
                XCTFail("\(answer) gave \(found)")
            } catch { XCTAssertEqual(error as? OKGProblem, problem, "\(answer)") }
        }
    }

    /// #14438: what the page says about the check; `has.dot` has no reads of its own that would say it.
    func testAFailedCheckIsShownWithoutAKnowledgeRouteToo() async throws {
        let allowed = OKGAllowed(), names = ["sample", "has.dot"]
        XCTAssertEqual(allowed.notice("has.dot", of: names), .checking)
        XCTAssertNil(allowed.notice("sample", of: names))
        OKGMac.reset { _ in OKGMac.refusal(503, "unavailable") }
        await allowed.check(PhoneOKGTests.api(), names)
        XCTAssertEqual(names.map { allowed.notice($0, of: names) }, [.problem(.unavailable), .problem(.unavailable)])
        XCTAssertEqual(allowed.names, [])
        OKGMac.reset { _ in OKGMac.refusal(403, "okg_off") }
        await allowed.check(PhoneOKGTests.api(), names)
        XCTAssertEqual(names.map { allowed.notice($0, of: names) }, [nil, .problem(.off)], "the reads of sample say it themselves")
        XCTAssertEqual(allowed.notice("has.dot", of: ["has.dot"]), .chooseAnother, "no switch would help")
        OKGMac.reset()
        await allowed.check(PhoneOKGTests.api(), names)
        XCTAssertEqual(names.map { allowed.notice($0, of: names) }, [nil, .chooseAnother])
        XCTAssertEqual(allowed.names, ["sample"])
    }
}
