import Testing
@testable import TrustyVoiceKit

struct WakePhraseTests {
    let phrase = WakePhrase.heyTrusty

    @Test func everyListedFormIsFound() {
        for form in phrase.forms { #expect(phrase.remainder(of: form + " call Anna") == "call Anna", "\(form)") }
    }

    @Test(arguments: [
        ("Hey Trusty", ""),
        ("HEY TRUSTY what is on my calendar", "what is on my calendar"),
        ("Hey, Trusty! What is on my calendar?", "What is on my calendar?"),
        (" “Hey Trusty,” call Anna", "call Anna"),
        ("Hey trustee, call Anna", "call Anna"),
        ("Hey Trusty, hey trustee, call Anna", "call Anna"),
        ("Hey Trusty call Anna and say hey Trusty", "call Anna and say hey Trusty"),
        ("Hey Trusty. Trusty is a dog", "Trusty is a dog")
    ])
    func theRestFollowsThePhrase(_ text: String, _ rest: String) {
        #expect(phrase.remainder(of: text) == rest)
    }

    @Test(arguments: [
        "", "hey", "trusty", "the trustee", "hey trust", "hey trust me", "hey trust everyone",
        "I said hey Trusty to it", "okay hey Trusty", "they trusty", "hey rusty", "hey trusted friend",
        "Hey Trusty's owner", "Hey Trusty’s owner", "hey trustyworthy"
    ])
    func otherWordsAreNoPhrase(_ text: String) {
        #expect(phrase.remainder(of: text) == nil)
    }

    @Test func onlyAnUnfinishedFormMayBeginThePhrase() {
        for text in ["hey", "Hay,", "Hey trust"] { #expect(phrase.mayBegin(with: text), "\(text)") }
        for text in ["", "hey trusty", "they", "hey you", "trust"] { #expect(!phrase.mayBegin(with: text), "\(text)") }
    }
}
