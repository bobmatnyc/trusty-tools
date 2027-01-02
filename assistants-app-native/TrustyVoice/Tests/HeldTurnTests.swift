import Testing
@testable import TrustyVoice

/// #14855: the forms that `reply_key` in crates/trusty-assistants/src/handoff/decline.rs takes: one of three words in any
/// case, the key of a proposal, and "." or "!" at the end.
struct HeldTurnTests {
    static let declines = ["decline pa-3f9c0a12be", "Cancel pa-3f9c0a12be.", " NO  PA-3F9C0A12BE !", "no\u{00A0}k-1", "decline k-pending",
                           "No 7b1c2a60-9f4e-4d0a-8c55-0e6f1d2a3b4c!", "cancel \n fix-login"]
    static let ordinaryNos = ["no", "No.", "no thanks", "No thanks!", "no, thanks", "cancel that", "Cancel it.", "cancel", "decline",
                              "no that's", "no no", "No, cancel the fix-login task.", "not pa-3f9c0a12be"]

    @Test(arguments: declines + ["yes", "Yes wa-0123456789."])
    func aYesAndADeclineAreHeld(text: String) { #expect(HeldTurn.matches(text)) }

    @Test(arguments: ordinaryNos + ["", "yes, go on"])
    func otherTextsPass(text: String) { #expect(!HeldTurn.matches(text)) }
}

struct SpokenApprovalTests {
    @Test(arguments: ["yes", "Yes.", " YES! ", "yes wa-0123456789", "Yes\u{00A0}WA-0123456789.", "yes \n pa-1 !", "yes please"])
    func aShortYesIsFound(text: String) { #expect(SpokenApproval.matches(text)) }

    @Test(arguments: ["", "yes, go on", "yes, please", "Yes, please.", "Yeah.", "Okay.", "OK", "Go ahead.", "yes do it now", "no", "yesterday", "What does yes mean?"])
    func otherTextsPass(text: String) { #expect(!SpokenApproval.matches(text)) }
}
