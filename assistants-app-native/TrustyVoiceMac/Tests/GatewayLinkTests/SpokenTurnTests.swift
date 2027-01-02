import ConversationTester
import Foundation
import Testing
import TrustyVoiceKit
@testable import GatewayLink

/// The server's `is_yes` (crates/trusty-assistants/src/ask/owner_turns.rs), written after it line by line.
private func serverTakesAsYes(_ text: String, id: String) -> Bool {
    func trimmed(_ text: Substring.UnicodeScalarView, start: Bool) -> Substring.UnicodeScalarView {
        var text = text
        while let last = text.last, last.properties.isWhitespace { text.removeLast() }
        while start, let first = text.first, first.properties.isWhitespace { text.removeFirst() }
        return text
    }
    var words = trimmed(text.unicodeScalars[...], start: true)
    if let last = words.last, last == "." || last == "!" { words.removeLast() }
    words = trimmed(words, start: false)
    let lower = String(words).lowercased().unicodeScalars
    guard lower.starts(with: "yes".unicodeScalars) else { return false }
    let rest = lower.dropFirst(3)
    guard let first = rest.first else { return true }
    return first.properties.isWhitespace && trimmed(rest, start: true).elementsEqual(id.lowercased().unicodeScalars)
}

/// An id as the server makes it.
private let actionID = "wa-0123456789"
/// Every scalar that Unicode counts as white space, as Rust and Swift do.
private let spaces = (UInt32(0)...0x3000).compactMap { Unicode.Scalar($0) }.filter { $0.properties.isWhitespace }.map { String($0) }
/// The first five are the ones in the server's own test.
private let serverForms = ["yes", " Yes. ", "YES!", "yes wa-0123456789", "Yes  WA-0123456789.", "yEs .", "\n yes\t!\n",
                           "yes\u{A0}wa-0123456789 !", "\u{3000}YES\u{2009}\u{2009}Wa-0123456789"]
/// The server's `reply_key` (crates/trusty-assistants/src/handoff/decline.rs), written after it line by line.
private func serverDeclines(_ text: String) -> String? {
    var words = text.trimmingCharacters(in: .whitespacesAndNewlines)
    if words.hasSuffix(".") || words.hasSuffix("!") { words.removeLast() }
    let parts = words.split(whereSeparator: \.isWhitespace).map(String.init)
    guard parts.count == 2, ["decline", "cancel", "no"].contains(parts[0].lowercased()) else { return nil }
    return parts[1]
}

/// The two kinds that the server makes, the ones of its tests, and some that an assistant could choose.
private let keys = ["pa-3f9c0a12be", "pa-0123456789", "7b1c2a60-9f4e-4d0a-8c55-0e6f1d2a3b4c", "k-1", "k-pending", "fix-login", "PR_42", "17", "task:login"]
private let ordinaryNos = ["no", "No.", "no thanks", "No thanks!", "no, thanks", "No, thank you.", "cancel that", "Cancel it.", "cancel", "decline",
                           "no problem", "no that's", "no that’s", "no thanks…", "no way?", "no no", "Decline politely.", "cancel the fix-login task", "no \u{FC}berhaupt"]

/// Neither the server nor the app takes them as an approval.
private let otherAnswers = ["yes, do it", "yes, send it", "yep", "ok", "okay.", "yeah", "y", "ok yes", "sure", "ja", "s\u{ED}", "da",
                            "\u{434}\u{430}", "\u{306F}\u{3044}", "\u{FF59}\u{FF45}\u{FF53}", "\"yes\"", "yes?", "yes\u{3002}", "yes but change the subject", "yesterday"]

/// The list of the assistants, with `fields` as the last ones of the default assistant.
func list(_ fields: String, others: String = "") -> String {
    #"{"default":"izzie","assistants":[{"id":"izzie","name":"Izzie"\#(fields)}\#(others)]}"#
}

let mark = #","features":["spoken_turn_v1"]"#

private let listsWithoutTheMark = [
    list(""), list(#","features":[]"#), list(#","features":["spoken_turn_v2","spoken_turn","Spoken_Turn_V1"]"#),
    list("", others: #",{"id":"other"\#(mark)}"#), list(#","features":[]"#, others: #",{"id":"other"\#(mark)}"#)
]

private let unclearLists = [
    list(#","features":null"#), list(#","features":"spoken_turn_v1""#), list(#","features":{"spoken_turn_v1":true}"#),
    list(#","features":true"#), list(#","features":["spoken_turn_v1",1]"#), list(#","features":[["spoken_turn_v1"]]"#),
    list(mark, others: #",{"id":"izzie","features":[]}"#), list("", others: #",{"id":"izzie"}"#),
    #"{"default":"izzie","assistants":[],"features":["spoken_turn_v1"]}"#, #"{"default":"izzie","assistants":[{"id":"other"}]}"#,
    #"{"assistants":[{"id":"izzie"\#(mark)}]}"#, #"{"default":"izzie"}"#, "", "<html>"
]

private let failedLists: [(FakeMac.Reply, SpokenTurnRefusal)] = [
    (FakeMac.Reply.fail(.notConnectedToInternet), SpokenTurnRefusal.unreachable), (.fail(.timedOut), .unreachable),
    (.json(404, "{}"), .unusableAnswer), (.json(500, list(mark)), .unusableAnswer), (.json(502, "{}"), .unusableAnswer),
    (.json(401, "{}"), .sessionEnded)
]

private let oldText = "console POST /ask: HTTP 502: x; protocol_mismatch"
private let oldCode = #","code":"spoken_marker_unsupported""#

/// A stream in which the turn fails, with `code` as the last fields of the event.
private func failure(_ text: String, _ code: String) -> FakeMac.Reply {
    .stream("event: failure\ndata: {\"error\":\"\(text)\"\(code)}\n\nevent: done\ndata: {}\n\n")
}

/// #14811: the mark of a spoken turn, from the question before the start to the receipt.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct SpokenTurnTests {
    /// The body of the last turn, and whether it is marked. Its length tells of any other field.
    private func marked(_ rig: Rig, _ text: String) throws -> Bool {
        let body = try #require(rig.mac.requests.last { $0.path == FakeMac.turnPath }).body
        let start = #"{"client_surface":"macos","#, end = #""text":"\#(text)","thread_id":"\#(FakeMac.thread)"}"#
        let fields = try JSONSerialization.jsonObject(with: body)
        let sorted = String(decoding: try JSONSerialization.data(withJSONObject: fields, options: .sortedKeys), as: UTF8.self)
        #expect(body.count == sorted.utf8.count)
        let isMarked = sorted == start + #""spoken":true,"# + end
        #expect(isMarked || sorted == start + end, "\(sorted)")
        return isMarked
    }

    @Test func aClearYesGivesTheGuardOfTheServer() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, list(#","features":["other","spoken_turn_v1"]"#, others: #",{"id":"other","features":7}"#))
        let conversation = try #require(await rig.open().conversation)
        #expect(conversation.approvalGuard == .server)
        #expect(rig.mac.count("/api/assistants") == 1)
        #expect(rig.mac.count("/api/assistants/izzie/threads") == 0, "the question starts nothing")
        #expect(await rig.turn("one", in: conversation).grown == ["It is noon."])
        #expect(try marked(rig, "one"))
    }

    /// The turn goes out as the iPhone app sends it, and its receipt needs no echo.
    @Test(arguments: listsWithoutTheMark)
    func withoutTheMarkOnlyTheAppChecks(body: String) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, body)
        rig.mac[FakeMac.turnPath] = receipt("")
        let conversation = try #require(await rig.open().conversation)
        #expect(conversation.approvalGuard == .appOnly)
        let turn = await rig.turn("one", in: conversation)
        #expect(turn.grown == ["It is noon."] && turn.problem == nil)
        #expect(try !marked(rig, "one"))
        #expect(rig.mac.count(FakeMac.cancelPath) == 0)
    }

    @Test(arguments: unclearLists)
    func anUnclearListStartsNothing(body: String) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, body)
        let start = await rig.open()
        #expect(start.conversation == nil)
        #expect(start.refusal == .unusableAnswer)
    }

    /// Neither a missing echo, nor a new sign-in, nor another answer of the Mac changes it. A new conversation is asked anew.
    @Test func aConversationKeepsItsGuard() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, list(mark))
        let strict = try #require(await rig.open().conversation)
        rig.mac["/api/assistants"] = .json(200, list(""))
        rig.mac[FakeMac.turnPath] = receipt("")
        for text in ["one", "two"] {
            #expect(await rig.turn(text, in: strict).problem == LinkProblem(LinkError.spokenUnmarked(cancelled: true)))
            #expect(try marked(rig, text))
        }
        rig.gateway.lock()
        await rig.gateway.unlock()
        #expect(await rig.turn("three", in: strict).problem == LinkProblem(LinkError.spokenUnmarked(cancelled: true)))
        #expect(try marked(rig, "three"))
        #expect(rig.mac.count(FakeMac.streamPath) == 0)

        let weaker = try #require(await rig.open().conversation)
        #expect(weaker.approvalGuard == .appOnly)
        rig.mac["/api/assistants"] = .json(200, list(mark))
        #expect(await rig.turn("four", in: weaker).problem == nil)
        #expect(try !marked(rig, "four"))
        #expect(await rig.open().conversation?.approvalGuard == .server)
    }

    /// #14811: the app sends nothing that the server takes as an approval: `is_yes` over the case, the spaces and the ends.
    @Test func theAppHoldsEveryYesOfTheServer() {
        for text in serverForms { #expect(serverTakesAsYes(text, id: actionID), "\(text)") }
        for text in otherAnswers + ["yes please", "yes!!", "yes wa-9999999999"] { #expect(!serverTakesAsYes(text, id: actionID), "\(text)") }
        #expect(spaces.count == 25)
        var taken = 0
        for word in ["yes", "Yes", "yEs", "yeS", "YEs", "YeS", "yES", "YES", "yes,", "yep", "ye\u{17F}", "yes\u{301}", "\u{200B}yes", "\u{FEFF}yes"] {
            for space in spaces {
                for rest in ["", space, space + actionID, space + space + actionID.uppercased()] {
                    for end in ["", ".", "!", space + ".", "." + space, "!!", "?", ","] {
                        let text = space + word + rest + end
                        guard serverTakesAsYes(text, id: actionID) else { continue }
                        taken += 1
                        if !SpokenApproval.matches(text) { Issue.record("the app would send \(text.debugDescription)") }
                    }
                }
            }
        }
        #expect(taken == 8 * 25 * 4 * 5)
    }

    @Test(arguments: [list(mark), list("")])
    func aYesAndADeclineAreHeldWithBothGuards(body: String) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, body)
        let conversation = try #require(await rig.open().conversation)
        let declines: [String] = keys.flatMap { ["no \($0)", "Cancel \($0).", " DECLINE  \($0) !"] }
        for text in serverForms + ["yes please", "yes!!"] + declines {
            let turn = await rig.turn(text, in: conversation)
            #expect(turn.grown.isEmpty && turn.problem == LinkProblem(LinkError.approval), "\(text)")
        }
        #expect(rig.mac.count("/api/assistants") == 1, "nothing was sent for them, not even a question")
        #expect(rig.mac.count(FakeMac.turnPath) == 0)
        for text in otherAnswers { #expect(await rig.turn(text, in: conversation).problem == nil, "\(text)") }
        #expect(rig.mac.count(FakeMac.turnPath) == otherAnswers.count)
    }

    @Test func theAppHoldsEveryDeclineOfTheServer() {
        for verb in ["decline", "Decline", "CANCEL", "cancel", "no", "No"] {
            for key in keys {
                for (start, space, end) in [("", " ", ""), (" ", "  ", "."), ("\n", "\t", "!"), ("", "\u{A0}", " ."), ("", " ", "! ")] {
                    let text = start + verb + space + key + end
                    #expect(serverDeclines(text) == key, "\(text)")
                    #expect(SpokenDecline.matches(text), "\(text)")
                }
            }
        }
    }

    @Test(arguments: [list(mark), list("")])
    func anOrdinaryNoIsSent(body: String) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, body)
        let conversation = try #require(await rig.open().conversation)
        for text in ordinaryNos {
            if let key = serverDeclines(text) { #expect(!keys.contains(key), "\(text)") }
            #expect(await rig.turn(text, in: conversation).problem == nil, "\(text)")
        }
        #expect(rig.mac.count(FakeMac.turnPath) == ordinaryNos.count)
    }

    @Test(arguments: failedLists)
    func aFailedCheckIsNamed(reply: FakeMac.Reply, expected: SpokenTurnRefusal) async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = reply
        #expect(await rig.open().refusal == expected)
        #expect(rig.mac.count("/api/assistants") == 1)
        #expect(rig.gateway.state == (expected == .sessionEnded ? .locked : .ready))
    }

    @Test func withoutASessionNothingIsAsked() async throws {
        let new = Rig()
        #expect(await new.open().refusal == .notPaired)
        let rig = try await Rig.ready()
        rig.gateway.lock()
        #expect(await rig.open().refusal == .notConnected)
        #expect(rig.mac.count("/api/assistants") == 0)
    }

    /// The chat stays with its assistant when the user chooses another default one.
    @Test func theAssistantOfTheChatCounts() async throws {
        let rig = try await Rig.ready()
        #expect(await rig.turn().problem == nil)
        rig.mac["/api/assistants"] = .json(200, #"{"default":"other","assistants":[{"id":"izzie"},{"id":"other"\#(mark)}]}"#)
        #expect(await rig.open().conversation?.approvalGuard == .appOnly)
        rig.mac["/api/assistants"] = .json(200, #"{"default":"other","assistants":[{"id":"izzie"\#(mark)},{"id":"other"}]}"#)
        #expect(await rig.open().conversation?.approvalGuard == .server)
    }

    @Test(arguments: ["", #","spoken":null"#, #","spoken":false"#, #","spoken":"true""#, #","spoken":1"#, #","spoken":[true]"#])
    func aReceiptWithoutTheMarkIsCancelledAndNotAnswered(end: String) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = receipt(end)
        let turn = await rig.turn()
        #expect(turn.grown.isEmpty)
        #expect(turn.problem == LinkProblem(LinkError.spokenUnmarked(cancelled: true)))
        #expect(rig.mac.turns(FakeMac.cancelPath) == [FakeMac.turn(1)])
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
    }

    @Test(arguments: [FakeMac.Reply.json(500, "{}"), .fail(.networkConnectionLost), .json(200, #"{"turn_id":"TURN","state":"cancelling"}"#),
                      .json(200, #"{"turn_id":"TURN","state":"done"}"#), .json(200, #"{"turn_id":"turn_x","state":"interrupted"}"#)])
    func aCancelThatFailsAsWellIsSaid(reply: FakeMac.Reply) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = receipt("")
        rig.mac[FakeMac.cancelPath] = reply
        let turn = await rig.turn()
        #expect(turn.grown.isEmpty)
        #expect(turn.problem == LinkProblem(LinkError.spokenUnmarked(cancelled: false)))
        #expect(turn.problem?.message.contains("did not confirm the cancel") == true)
        #expect(rig.mac.count(FakeMac.cancelPath) == 1)
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
    }

    /// The mark is confirmed, but the turn may be in another chat.
    @Test(arguments: ["", #","thread":null"#, #","thread":"x""#, #","thread":{}"#, #","thread":{"id":"thr_fedcba9876543210"}"#])
    func aReceiptWithoutThisChatIsCancelledToo(thread: String) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = .json(200, #"{"turn_id":"TURN","spoken":true\#(thread)}"#)
        let turn = await rig.turn()
        #expect(turn.grown.isEmpty)
        #expect(turn.problem == LinkProblem(LinkError.spokenUnmarked(cancelled: true)))
        #expect(rig.mac.turns(FakeMac.cancelPath) == [FakeMac.turn(1)])
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
    }

    /// The gateway also sends it when the chat server took the turn and its answer was lost.
    @Test func a502OnThePostIsNotConfirmedAndNotRepeated() async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.turnPath] = .json(502, "{}")
        #expect(await rig.turn().problem == LinkProblem(LinkError.notConfirmed))
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(rig.mac.count(FakeMac.streamPath) == 0)
    }

    /// The post only stores the turn. An older assistant refuses when the stream asks it.
    @Test(arguments: [(oldText, oldCode), ("x", oldCode), (oldText, ""), (oldText, #","code":7"#)])
    func anOlderAssistantRefusesInTheStream(text: String, code: String) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.streamPath] = failure(text, code)
        let turn = await rig.turn()
        #expect(turn.grown.isEmpty)
        #expect(turn.problem == LinkProblem(LinkError.spokenRefused))
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(rig.mac.count(FakeMac.streamPath) == 1)
    }

    @Test(arguments: [("console POST /ask: HTTP 502: x; ask", ""), ("console POST /ask: HTTP 500: x; protocol_mismatch", ""),
                      ("x", #","code":"other""#), ("x", #","code":null"#)])
    func anyOtherFailureStaysOne(text: String, code: String) async throws {
        let rig = try await Rig.ready()
        rig.mac[FakeMac.streamPath] = failure(text, code)
        #expect(await rig.turn().problem == LinkProblem(LinkError.failed(text)))
    }

    /// The question was answered for izzie, but the first turn goes to the new default assistant, an older one.
    @Test func anotherDefaultAssistantAfterTheCheckIsStoppedByItsRefusal() async throws {
        let rig = try await Rig.ready()
        rig.mac["/api/assistants"] = .json(200, list(mark))
        let conversation = try #require(await rig.open().conversation)
        let other = "/api/assistants/other", turn = FakeMac.turn(9)
        rig.mac["/api/assistants"] = .json(200, #"{"default":"other","assistants":[{"id":"izzie"\#(mark)},{"id":"other","features":[]}]}"#)
        rig.mac[other + "/threads"] = .json(200, #"{"id":"\#(FakeMac.thread)","assistant":"other"}"#)
        rig.mac[other + "/chat/turn"] = .json(200, #"{"turn_id":"\#(turn)","thread":{"id":"\#(FakeMac.thread)"},"spoken":true}"#)
        rig.mac[other + "/chat/stream/*"] = failure(oldText, oldCode)
        let end = await rig.turn(in: conversation)
        #expect(end.grown.isEmpty)
        #expect(end.problem == LinkProblem(LinkError.spokenRefused))
        #expect(end.problem?.endsListening == true)
        #expect(rig.mac.count(other + "/chat/turn") == 1)
        #expect(rig.mac.count(FakeMac.turnPath) == 0)
        #expect(await rig.open().conversation?.approvalGuard == .appOnly, "the next conversation asks for the new one")
    }

    @Test func eachSpokenRefusalHasOneSentence() {
        let texts = SpokenTurnRefusal.allCases.map(\.localizedDescription)
        #expect(Set(texts).count == SpokenTurnRefusal.allCases.count)
        for text in texts { #expect(text.hasSuffix(".") && text.filter { $0 == "." }.count == 1, "\(text)") }
    }

    /// The page writes "Not sent." before the text.
    @Test func noTextRepeatsNotSent() {
        for error in [LinkError.locked, .unpaired, .expired, .connecting, .approval, .cancelledBeforeSending, .notSent("x")] {
            let problem = LinkProblem(error)
            #expect(problem.turn == .notSent && !problem.message.hasPrefix("Not sent"), "\(error)")
        }
        #expect(LinkProblem(LinkError.notSent("x")).message == "x")
        #expect(LinkProblem(LinkError.approval).message.hasPrefix("Trusty Voice does not approve or decline actions. Do that in Trusty Assistants."))
    }
}
