import AppKit
import CoreServices
import Darwin
import ObjectiveC
import ScriptGate

// Why: the gate must be tried with real programs and real events, and no person may have to answer a question of macOS.
// What: a small program without a window, not part of the app. It never sends an event for which macOS would ask: it looks
// first with `AEDeterminePermissionToAutomateTarget`, and each event also carries `kAEDoNotPromptForUserConsent`.
// Test: scripts/script-gate-check.sh runs it.

/// At once, because the listener is ended from outside.
func say(_ text: String) { FileHandle.standardOutput.write(Data((text + "\n").utf8)) }

func stop(_ text: String) -> Never {
    FileHandle.standardError.write(Data((text + "\n").utf8))
    exit(64)
}

/// Written by macOS itself, for a process of the same user.
func token(of process: Int32) -> Data? {
    var name = mach_port_name_t(0)
    guard task_name_for_pid(task_self_trap(), process, &name) == KERN_SUCCESS else { return nil }
    var token = audit_token_t()
    var count = mach_msg_type_number_t(MemoryLayout<audit_token_t>.size / MemoryLayout<natural_t>.size)
    let result = withUnsafeMutablePointer(to: &token) { place in
        place.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { task_info(name, task_flavor_t(TASK_AUDIT_TOKEN), $0, &count) }
    }
    return result == KERN_SUCCESS ? withUnsafeBytes(of: &token) { Data($0) } : nil
}

/// What a false sender could write into its event: the token of another program, a call inside one process, and root.
func falseValue(_ name: String, claimed: Data?) -> NSAppleEventDescriptor? {
    switch name {
    case "tokn": claimed.flatMap { NSAppleEventDescriptor(descriptorType: fourCharacters("tokn"), data: $0) }
    case "esrc": NSAppleEventDescriptor(int32: 1).coerce(toDescriptorType: fourCharacters("shor"))
    case "seid": NSAppleEventDescriptor(int32: 0)
    default: nil
    }
}

func keyword(_ name: String) -> AEKeyword { name.utf8.reduce(0) { $0 << 8 | AEKeyword($1) } }

/// "status" is what macOS returns for the sending. It can also be the answer of a handler, so it does not say "not sent".
/// Only -1744 says that.
struct Outcome {
    var status: OSStatus
    var error: Int32 = 0
    var hasValue = false
    var text: String { status == noErr ? "answer \(error)" : status == -1744 ? "not sent -1744" : "status \(status)" }
}

func send(_ type: String, _ id: String, to target: NSAppleEventDescriptor, label: String = "", false forged: NSAppleEventDescriptor? = nil,
          object: NSAppleEventDescriptor? = nil) -> Outcome {
    let event = NSAppleEventDescriptor(eventClass: keyword(type), eventID: keyword(id), targetDescriptor: target,
                                       returnID: -1, transactionID: 0)
    // Nothing may open it, so it need not be there.
    event.setParam(object ?? NSAppleEventDescriptor(fileURL: URL(filePath: "/nothing-there.m4a")), forKeyword: keyword("----"))
    event.setParam(NSAppleEventDescriptor(string: label), forKeyword: keyword("labl"))
    guard let place = event.aeDesc else { stop("no event") }
    if let forged {
        let result = AEPutAttributeDesc(UnsafeMutablePointer(mutating: place), keyword(label), forged.aeDesc)
        // Read back before sending: without the false value this is an ordinary event, and it proves nothing.
        let there = event.attributeDescriptor(forKeyword: keyword(label))
        let isThere = there?.descriptorType == forged.descriptorType && there?.data == forged.data
        say("false \(label) \(result != 0 ? "refused \(result)" : isThere ? "written" : "absent")")
    }
    var answer = AppleEvent()
    let mode = Int(kAEWaitReply) | Int(kAENeverInteract) | 0x0002_0000 // kAEDoNotPromptForUserConsent
    let status = AESendMessage(place, &answer, AESendMode(mode), 10 * 60)
    guard status == noErr else { return Outcome(status: status) }
    let reply = NSAppleEventDescriptor(aeDescNoCopy: &answer)
    return Outcome(status: status, error: reply.paramDescriptor(forKeyword: keyword("errn"))?.int32Value ?? 0,
                   hasValue: reply.paramDescriptor(forKeyword: keyword("----")) != nil)
}

/// Who ran since the last event: "ours" for the refusal of the gate, else the class of a script command.
enum Seen { nonisolated(unsafe) static var names: [String] = [] }

/// An error number does not say whose it is. So this writes down each call of the refusal and of any script command, and then
/// lets it run as before. The code of the gate stays as it is.
func watch() {
    typealias Refuse = @convention(c) (AnyObject, Selector, NSAppleEventDescriptor, NSAppleEventDescriptor) -> Void
    typealias Execute = @convention(c) (AnyObject, Selector) -> AnyObject?
    let refuse = NSSelectorFromString("refuse:reply:"), execute = NSSelectorFromString("executeCommand")
    guard let ours = class_getInstanceMethod(EventGate.self, refuse),
          let command = class_getInstanceMethod(NSScriptCommand.self, execute) else { stop("nothing to watch") }
    let oldRefuse = unsafeBitCast(method_getImplementation(ours), to: Refuse.self)
    let newRefuse: @convention(block) (AnyObject, NSAppleEventDescriptor, NSAppleEventDescriptor) -> Void = { me, event, reply in
        Seen.names.append("ours")
        oldRefuse(me, refuse, event, reply)
    }
    method_setImplementation(ours, imp_implementationWithBlock(newRefuse))
    let oldExecute = unsafeBitCast(method_getImplementation(command), to: Execute.self)
    let newExecute: @convention(block) (AnyObject) -> AnyObject? = { me in
        Seen.names.append(NSStringFromClass(type(of: me)))
        return oldExecute(me, execute)
    }
    method_setImplementation(command, imp_implementationWithBlock(newExecute))
}

/// Whether this process has a handler for exactly this event.
func hasHandler(_ type: String, _ id: String) -> String {
    var handler: AEEventHandlerUPP?
    // `SRefCon` in the header, a `void *`; Swift does not see that name.
    var more: UnsafeMutableRawPointer?
    return AEGetEventHandler(keyword(type), keyword(id), &handler, &more, false) == noErr ? "yes" : "no"
}

/// "name of application" or "version of application", as AppleScript writes it.
func property(_ code: String) -> NSAppleEventDescriptor {
    let record = NSAppleEventDescriptor.record()
    record.setDescriptor(NSAppleEventDescriptor(typeCode: keyword("prop")), forKeyword: keyword("want"))
    record.setDescriptor(NSAppleEventDescriptor(enumCode: keyword("prop")), forKeyword: keyword("form"))
    record.setDescriptor(NSAppleEventDescriptor(typeCode: keyword(code)), forKeyword: keyword("seld"))
    record.setDescriptor(NSAppleEventDescriptor.null(), forKeyword: keyword("from"))
    guard let object = record.coerce(toDescriptorType: keyword("obj ")) else { stop("no object") }
    return object
}

@MainActor final class Listener: NSObject {
    /// macOS lets some general events through without a question, so one of them can show what an event carries.
    @objc func opened(_ event: NSAppleEventDescriptor, reply: NSAppleEventDescriptor) {
        let label = event.paramDescriptor(forKeyword: keyword("labl"))?.stringValue ?? ""
        let there = ["tokn", "acat", "esrc", "seid"].filter { event.attributeDescriptor(forKeyword: keyword($0)) != nil }
        say("attributes \(label): \(there.joined(separator: " "))")
        let identity = CallerCheck.identity(of: event)
        let source = event.attributeDescriptor(forKeyword: keyword("esrc")).map { String($0.int32Value) } ?? "none"
        let user = event.attributeDescriptor(forKeyword: keyword("seid")).map { String($0.int32Value) } ?? "none"
        say("event \(label): sender \(sender(event)) source \(source) user \(user) from \(identity?.rule ?? "nobody")")
        let answer: GateAnswer = identity == nil ? .notIdentified : .notAllowed
        reply.setParam(NSAppleEventDescriptor(int32: Int32(answer.rawValue)), forKeyword: keyword("errn"))
    }

    /// The process number, the sixth number of the token.
    private func sender(_ event: NSAppleEventDescriptor) -> String {
        guard let token = event.attributeDescriptor(forKeyword: keyword("tokn"))?.data, token.count == 32 else { return "none" }
        return String(token.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 20, as: Int32.self) })
    }
}

/// Closes the gate in the same two notifications as Trusty Voice. `work` gets whether it is closed; then the main loop runs.
@MainActor final class Start: NSObject, NSApplicationDelegate {
    private let work: @MainActor (Bool) -> Void
    init(_ work: @escaping @MainActor (Bool) -> Void) { self.work = work }
    func applicationWillFinishLaunching(_ notification: Notification) { EventGate.close() }
    func applicationDidFinishLaunching(_ notification: Notification) { work(EventGate.close()) }

    static func run(_ work: @escaping @MainActor (Bool) -> Void) {
        let start = Start(work)
        NSApplication.shared.delegate = start
        NSApplication.shared.setActivationPolicy(.prohibited)
        // It ends by itself, also when the script that started it is gone.
        alarm(60)
        withExtendedLifetime(start) { NSApplication.shared.run() }
    }
}

/// Another handler for get and set, as Cocoa could put it there later. Its answer is 1.
@MainActor final class Stranger: NSObject {
    func takeGetAndSet() {
        for id in ["getd", "setd"] {
            NSAppleEventManager.shared().setEventHandler(
                self, andSelector: #selector(answer(_:reply:)), forEventClass: keyword("core"), andEventID: keyword(id))
        }
    }

    @objc func answer(_ event: NSAppleEventDescriptor, reply: NSAppleEventDescriptor) {
        Seen.names.append("stranger")
        reply.setParam(NSAppleEventDescriptor(int32: 1), forKeyword: keyword("errn"))
    }
}

/// Sends the events to this process and says who ran. "zzzz" is an event that nobody knows, for comparison.
@MainActor func measure(_ run: String, _ labels: [String], from first: Int) {
    let me = NSAppleEventDescriptor.currentProcess()
    for (index, label) in labels.enumerated() {
        let type = label == "Begn" ? "TVsc" : "core"
        let object: NSAppleEventDescriptor? = label == "name" ? property("pnam") : label == "vers" ? property("vers") : nil
        let id = object == nil ? label : "getd"
        let before = hasHandler(type, id)
        Seen.names = []
        let outcome = send(type, id, to: me, object: object)
        let ran = Seen.names.isEmpty ? "nobody" : Seen.names.joined(separator: "+")
        // Never the value itself.
        say("\(run) \(first + index) \(label) status \(outcome.status) error \(outcome.error) value \(outcome.hasValue ? "yes" : "no") "
            + "ran \(ran) handler \(before)>\(hasHandler(type, id))")
    }
}

let words = CommandLine.arguments.dropFirst()
let number = words.dropFirst().first.flatMap { Int32($0) }
switch (words.first, number) {
case ("wait", _):
    sleep(60)
case ("identity", let process?):
    say(token(of: process).flatMap { CallerCheck.identity(ofToken: $0) }?.rule ?? "nobody")
case ("ended", _):
    let child = Process()
    child.executableURL = URL(filePath: "/bin/sleep")
    child.arguments = ["30"]
    try child.run()
    guard let old = token(of: child.processIdentifier) else { stop("no token") }
    let before = CallerCheck.identity(ofToken: old)?.rule ?? "nobody"
    child.terminate()
    child.waitUntilExit()
    say("\(before), then \(CallerCheck.identity(ofToken: old)?.rule ?? "nobody")")
case ("measure", _):
    guard let run = words.dropFirst().first, run == "app" || run == "broken" else { stop("measure app or broken") }
    watch()
    // The watching itself is tried first: without it "nobody" would mean nothing.
    let trial = NSAppleEventDescriptor(eventClass: keyword("aevt"), eventID: keyword("ansr"), targetDescriptor: nil, returnID: -1, transactionID: 0)
    _ = (EventGate.self as NSObject.Type).init().perform(NSSelectorFromString("refuse:reply:"), with: trial, with: trial)
    say("\(run) watch \(Seen.names == ["ours"] ? "yes" : "no")")
    let order = ["Begn", "getd", "setd", "Begn", "getd", "setd", "cnte", "crel", "delo", "move", "clon", "doex", "save", "clos",
                 "zzzz", "name", "vers", "getd", "setd"]
    Start.run { isClosed in
        say("\(run) closed \(isClosed ? "yes" : "no")")
        measure(run, order, from: 1)
        Task {
            try? await Task.sleep(for: .seconds(1))
            measure(run, order, from: 20)
            // Only the app with its dictionary has the command, which closes the gate again.
            if run == "app" {
                let stranger = Stranger()
                stranger.takeGetAndSet()
                measure(run, ["getd", "setd", "Begn", "getd", "setd"], from: 39)
                withExtendedLifetime(stranger) {}
            }
            exit(0)
        }
    }
case ("listen", _):
    let listener = Listener()
    Start.run { _ in
        NSAppleEventManager.shared().setEventHandler(
            listener, andSelector: #selector(Listener.opened(_:reply:)), forEventClass: fourCharacters("aevt"), andEventID: fourCharacters("odoc"))
        say("listening")
    }
case ("call", let process?):
    guard let claimed = words.dropFirst(2).first.flatMap({ Int32($0) }).flatMap({ token(of: $0) }) else { stop("no token to claim") }
    let target = NSAppleEventDescriptor(processIdentifier: process)
    say("caller \(getpid())")
    for (label, type, id) in [("Begn", "TVsc", "Begn"), ("odoc", "aevt", "odoc"), ("tokn", "aevt", "odoc"),
                              ("esrc", "aevt", "odoc"), ("seid", "aevt", "odoc")] {
        let may = AEDeterminePermissionToAutomateTarget(target.aeDesc, keyword(type), keyword(id), false)
        guard may == noErr else {
            say("\(label) not sent \(may)")
            continue
        }
        say("\(label) \(send(type, id, to: target, label: label, false: falseValue(label, claimed: claimed)).text)")
    }
default:
    stop("usage: gate-probe wait | identity <pid> | ended | measure app|broken | listen | call <pid> <pid of the claimed program>")
}
