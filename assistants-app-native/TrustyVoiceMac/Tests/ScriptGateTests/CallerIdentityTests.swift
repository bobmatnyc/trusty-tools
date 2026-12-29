import Foundation
import Testing
@testable import ScriptGate

/// A token of eight numbers; the second is the user.
private func token(user: UInt32 = 501, process: UInt32 = 77) -> Data {
    [501, user, 20, user, 20, process, 100, 3].reduce(into: Data()) { data, number in
        withUnsafeBytes(of: number as UInt32) { data.append(contentsOf: $0) }
    }
}

struct EventFactsTests {
    private let good = EventFacts(token: token(), actualToken: token(), source: 3, user: 501)

    @Test func anEventFromAnotherProcessOfThisUserIsTaken() {
        #expect(good.trustedToken(me: 501) == token())
        #expect(EventFacts(token: token(), source: 3).trustedToken(me: 501) == token())
    }

    @Test func aFalseSenderIsRefused() {
        var facts = [EventFacts(token: nil, source: 3, user: 501), EventFacts(token: Data(), source: 3, user: 501),
                     EventFacts(token: token().dropLast(), source: 3, user: 501)]
        // Unknown, a call in this process, this process, another Mac, and no word about it.
        facts += [0, 1, 2, 4, nil].map { EventFacts(token: token(), source: $0, user: 501) }
        // One process sends for another.
        facts.append(EventFacts(token: token(), actualToken: token(process: 78), source: 3, user: 501))
        facts.append(EventFacts(token: token(), actualToken: Data(), source: 3, user: 501))
        // Another user; also when the two places that say so do not agree.
        facts.append(EventFacts(token: token(user: 502), source: 3, user: 502))
        facts.append(EventFacts(token: token(user: 502), source: 3, user: 501))
        facts.append(EventFacts(token: token(), source: 3, user: 0))
        for fact in facts { #expect(fact.trustedToken(me: 501) == nil, "\(fact)") }
    }
}

struct CallerIdentityTests {
    private let hash = Data((0..<20).map { UInt8($0) })

    /// Code that macOS finds to be of this kind: it fulfils only rules that begin so.
    private func identity(_ code: CodeFacts, is prefix: String?) -> CallerIdentity? {
        CallerIdentity.of(code) { rule in prefix.map { rule.hasPrefix($0) } ?? false }
    }

    @Test func eachKindOfCallerHasItsOwnRule() {
        let apple = identity(CodeFacts(identifier: "com.apple.osascript", hash: hash, isAdHoc: false), is: "anchor apple and")
        #expect(apple == .apple(identifier: "com.apple.osascript"))
        #expect(apple?.rule == "anchor apple and identifier \"com.apple.osascript\"")
        let signed = CodeFacts(identifier: "com.example.app", team: "ABCDE12345", hash: hash, isAdHoc: false)
        let developer = identity(signed, is: "anchor apple generic and")
        #expect(developer == .developer(identifier: "com.example.app", team: "ABCDE12345"))
        #expect(developer?.rule == "anchor apple generic and certificate leaf[subject.OU] = \"ABCDE12345\" and identifier \"com.example.app\"")
        let adHoc = identity(CodeFacts(identifier: "tool", hash: hash, isAdHoc: true), is: "cdhash")
        #expect(adHoc?.rule == "cdhash H\"000102030405060708090a0b0c0d0e0f10111213\"")
    }

    @Test func aCallerWithoutASureSignatureIsRefused() {
        let code = CodeFacts(identifier: "com.example.app", team: "ABCDE12345", hash: hash, isAdHoc: false)
        #expect(identity(code, is: nil) == nil, "self-signed: it fulfils no rule")
        var noTeam = code
        noTeam.team = nil
        #expect(identity(noTeam, is: "anchor apple generic") == nil)
        #expect(identity(CodeFacts(isAdHoc: false), is: "") == nil, "unsigned")
        #expect(identity(CodeFacts(identifier: "x", hash: Data([1]), isAdHoc: true), is: "") == nil)
        #expect(identity(CodeFacts(identifier: "x", hash: hash, isAdHoc: true), is: nil) == nil, "changed while it runs")
    }

    @Test func aBorrowedNameGivesNobodyElsesIdentity() {
        let apples = CodeFacts(identifier: "com.apple.osascript", hash: hash, isAdHoc: true)
        #expect(identity(apples, is: "") == .adHoc(hash: "000102030405060708090a0b0c0d0e0f10111213"), "ad hoc code, whatever its name")
        var rebuilt = apples
        rebuilt.hash = Data((1..<21).map { UInt8($0) })
        #expect(identity(rebuilt, is: "") != identity(apples, is: ""))
        let one = CodeFacts(identifier: "com.example.app", team: "ABCDE12345", hash: hash, isAdHoc: false)
        var other = one
        other.team = "ZZZZZ12345"
        #expect(identity(one, is: "anchor apple generic") != identity(other, is: "anchor apple generic"))
    }

    /// A name that ends the quotation could write its own rule.
    @Test(arguments: ["a\" or anchor apple or identifier \"b", "a\\", "ABCDE\"2345", "a b", "", "a\n", "é", String(repeating: "a", count: 256)])
    func aNameThatIsNotPlainIsRefused(name: String) {
        #expect(identity(CodeFacts(identifier: name, team: "ABCDE12345", hash: hash, isAdHoc: false), is: "") == nil)
        #expect(identity(CodeFacts(identifier: "x", team: name, hash: hash, isAdHoc: false), is: "anchor apple generic") == nil)
    }

    @Test func thereAreTwoAnswersAndNeitherTellsWhoCalled() {
        #expect(GateAnswer(nil, isClosed: true).rawValue == 10_003 && GateAnswer(.apple(identifier: "secret.name"), isClosed: true).rawValue == 10_001)
        #expect(GateAnswer.allCases.count == 2)
        for answer in GateAnswer.allCases { #expect(answer.line.hasPrefix("Trusty Voice ") && !answer.line.contains("secret")) }
    }
}
