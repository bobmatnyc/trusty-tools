import Foundation
import Testing
@testable import ScriptGate

@MainActor struct EventGateTests {
    private func event(_ type: StaticString, _ id: StaticString) -> NSAppleEventDescriptor {
        NSAppleEventDescriptor(eventClass: fourCharacters(type), eventID: fourCharacters(id), targetDescriptor: nil,
                               returnID: -1, transactionID: 0)
    }

    @Test func theGeneralEventsAreNotHandled() {
        let names: [StaticString] = ["getd", "setd", "cnte", "crel", "delo", "move", "clon", "doex", "save", "clos"]
        #expect(EventGate.closedEvents.count == names.count)
        for name in names {
            #expect(EventGate.closedEvents.contains(fourCharacters(name)))
            let reply = self.event("aevt", "ansr")
            EventGate().refuse(self.event("core", name), reply: reply)
            #expect(reply.paramDescriptor(forKeyword: fourCharacters("errn"))?.int32Value == -1_708)
            #expect(reply.numberOfItems == 1, "nothing else in the answer")
        }
        #expect(!EventGate.closedEvents.contains(fourCharacters("quit")))
    }

    /// As measured: loading the dictionary puts Cocoa's own handlers for get and set there.
    @Test func theDictionaryCannotReplaceTheRefusals() {
        var handlers: [FourCharCode: String] = [:]
        func load() -> Bool {
            handlers[fourCharacters("getd")] = "Cocoa"
            handlers[fourCharacters("setd")] = "Cocoa"
            return true
        }
        let isClosed = EventGate.close(load: load) { handlers[$0] = "ours" }
        #expect(isClosed)
        for event in EventGate.closedEvents { #expect(handlers[event] == "ours") }
    }

    @Test func eachCallClosesTheGateFirst() {
        var steps: [String] = []
        func call(isClosed: Bool) -> GateAnswer {
            BeginTranscription.answer(closing: { steps.append("close"); return isClosed },
                                      caller: { steps.append("caller"); return .apple(identifier: "com.apple.osascript") })
        }
        let good = call(isClosed: true), bad = call(isClosed: false)
        #expect(good == .notAllowed && bad == .notIdentified)
        #expect(steps == ["close", "caller", "close", "caller"])
    }

    @Test func withoutTheDictionaryTheGateIsNotClosedAndIdentifiesNobody() {
        var refused: [FourCharCode] = []
        let isClosed = EventGate.close(load: { false }) { refused.append($0) }
        #expect(!isClosed)
        #expect(refused == EventGate.closedEvents, "the refusals are there all the same")
        #expect(GateAnswer(.apple(identifier: "com.apple.osascript"), isClosed: isClosed) == .notIdentified)
    }

    /// What a caller writes into its event are parameters. Only attributes count, and macOS writes them.
    @Test func aNameInTheEventChangesNothing() {
        let event = self.event("TVsc", "Begn")
        let numbers: [UInt32] = [501, geteuid(), 20, geteuid(), 20, 77, 100, 3]
        let token = NSAppleEventDescriptor(descriptorType: fourCharacters("tokn"), data: numbers.withUnsafeBytes { Data($0) })!
        event.setParam(token, forKeyword: fourCharacters("tokn"))
        event.setParam(NSAppleEventDescriptor(int32: 3), forKeyword: fourCharacters("esrc"))
        event.setParam(NSAppleEventDescriptor(int32: Int32(bitPattern: geteuid())), forKeyword: fourCharacters("seid"))
        event.setParam(NSAppleEventDescriptor(string: "com.apple.osascript"), forKeyword: fourCharacters("from"))
        #expect(EventFacts(event).trustedToken(me: geteuid()) == nil)
        #expect(CallerCheck.identity(of: event) == nil)
        #expect(CallerCheck.identity(of: nil) == nil)
    }

    @Test func theFactsAreReadFromTheirPlaces() {
        let token = Data((0..<32).map { UInt8($0) })
        let values: [FourCharCode: NSAppleEventDescriptor] = [
            fourCharacters("esrc"): NSAppleEventDescriptor(int32: 3), fourCharacters("seid"): NSAppleEventDescriptor(int32: 501),
            fourCharacters("tokn"): NSAppleEventDescriptor(descriptorType: fourCharacters("tokn"), data: token)!]
        #expect(EventFacts { values[$0] } == EventFacts(token: token, actualToken: nil, source: 3, user: 501))
        #expect(EventFacts { _ in nil } == EventFacts())
    }

    /// The token of a process that never was.
    @Test func aProcessThatIsNotThereHasNoIdentity() {
        let numbers: [UInt32] = [501, geteuid(), 20, geteuid(), 20, 99_999_999, 100, 3]
        #expect(CallerCheck.identity(ofToken: numbers.withUnsafeBytes { Data($0) }) == nil)
        #expect(CallerCheck.identity(ofToken: Data()) == nil)
    }
}
