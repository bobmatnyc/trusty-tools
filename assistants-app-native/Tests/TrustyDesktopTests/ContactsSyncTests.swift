import AppKit
import Contacts
import SwiftUI
import Vision
import XCTest
@testable import TrustyDesktop

/// A made-up address book. No test makes a `CNContactStore`.
private final class MadeUpBook: AddressBook, @unchecked Sendable {
    private let lock = NSLock()
    private var state: ContactsAccess
    private var done: [String] = []
    let answer: ContactsAccess
    let all: [ContactAccount]
    let people: [SyncContact]
    let gate: DispatchSemaphore?

    init(_ state: ContactsAccess, answer: ContactsAccess = .all, accounts: [ContactAccount] = [MadeUpBook.cloud, MadeUpBook.work, MadeUpBook.onThisMac],
         people: [SyncContact] = [MadeUpBook.ada, MadeUpBook.ben], gate: DispatchSemaphore? = nil) {
        self.state = state
        self.answer = answer
        all = accounts
        self.people = people
        self.gate = gate
    }

    static let cloud = ContactAccount(id: "account-1", name: "iCloud", kind: .cardDAV)
    static let work = ContactAccount(id: "account-2", name: "Work", kind: .cardDAV)
    static let onThisMac = ContactAccount(id: "account-3", name: "", kind: .local)
    static let ada = SyncContact(id: "id-1", name: "Ada Lark", addresses: ["ada@example.com"], phones: ["+1 555 0100"],
                                 organization: "Example", title: "Pilot")!
    static let ben = SyncContact(id: "id-2", name: "", addresses: [], phones: ["555 0101"], organization: "", title: "")!

    var log: [String] { lock.withLock { done } }
    func access() -> ContactsAccess { lock.withLock { state } }
    func ask() async { lock.withLock { done.append("ask"); state = answer } }
    func accounts() throws -> [ContactAccount] { lock.withLock { done.append("accounts") }; return all }
    func contacts(in account: ContactAccount) throws -> [SyncContact] {
        lock.withLock { done.append("read " + account.id) }
        _ = gate?.wait(timeout: .now() + 5)
        return people
    }
}

/// Answers a contacts route with what `answers` holds for its last word, and keeps what was sent.
private final class ContactsTransport: URLProtocol, @unchecked Sendable {
    final class Server: @unchecked Sendable {
        private let lock = NSLock()
        private var answers: [String: (Int, String)] = [:]
        private var sent: [(verb: String, body: Data, origin: String?)] = []
        func reset(_ answers: [String: (Int, String)]) { lock.withLock { self.answers = answers; sent = [] } }
        func set(_ verb: String, _ status: Int, _ text: String) { lock.withLock { answers[verb] = (status, text) } }
        var requests: [(verb: String, body: Data, origin: String?)] { lock.withLock { sent } }
        var verbs: [String] { requests.map(\.verb) }
        func answer(_ request: URLRequest, _ body: Data) -> (Int, String) {
            let path = request.url?.path ?? ""
            if path == "/api/assistants" { return (200, #"{"default":"izzie","backend":"console http://127.0.0.1:12345"}"#) }
            guard path.hasPrefix("/api/console/assistants/settings/contacts/"), request.httpMethod == "POST",
                  request.value(forHTTPHeaderField: "X-TA-Signature") != nil else { return (500, "") }
            let verb = (path as NSString).lastPathComponent
            return lock.withLock {
                sent.append((verb, body, request.value(forHTTPHeaderField: "Origin")))
                return answers[verb] ?? (500, "")
            }
        }
    }
    static let server = Server()

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        var body = Data()
        if let stream = request.httpBodyStream {
            stream.open()
            var buffer = [UInt8](repeating: 0, count: 65536)
            while case let count = stream.read(&buffer, maxLength: buffer.count), count > 0 { body.append(contentsOf: buffer.prefix(count)) }
            stream.close()
        }
        let (status, text) = Self.server.answer(request, body)
        guard let url = request.url, let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: nil) else { return }
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
}

/// #14462: the contacts of the owner are read at a tap, previewed, written at a second tap, and never kept.
@MainActor final class ContactsSyncTests: XCTestCase {
    private static let accept = String(repeating: "a", count: 64)
    private static func report(run: String? = nil, last: String? = "contacts-1", new: Int = 1, changed: Int = 1) -> String {
        let word = { (text: String?) in text.map { "\"\($0)\"" } ?? "null" }
        return #"{"version":1,"assistant":"izzie","dry_run":\#(run == nil),"contacts":2,"new":\#(new),"changed":\#(changed),"unchanged":0,"named":0,"left":{"two people for one contact":2},"values_left":3,"gone":1,"accept":"\#(accept)","run":\#(word(run)),"last_run":\#(word(last))}"#
    }
    private static let undone = #"{"version":1,"assistant":"izzie","removed":1,"restored":1,"already":0,"left":2}"#
    private static let state = #"{"version":1,"assistant":"izzie","last_run":"contacts-1"}"#
    private static let answers = ["state": (200, state), "preview": (200, report()), "apply": (200, report(run: "contacts-2")), "undo": (200, undone)]
    private var server: ContactsTransport.Server { ContactsTransport.server }

    /// The session closes at the end of the test.
    private func make(_ book: MadeUpBook, _ answers: [String: (Int, String)] = ContactsSyncTests.answers) -> ContactsSync {
        server.reset(answers)
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [ContactsTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "contacts", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: configuration)
        addTeardownBlock { @MainActor in session.close() }
        return ContactsSync(api: ChatAPI(session: session), book: book)
    }

    func testMacOSAsksOnlyAtTheTapAndARefusalOnlySaysHowToAllowIt() async {
        let book = MadeUpBook(.unasked, answer: .refused)
        let sync = make(book)
        await sync.open()
        XCTAssertEqual(book.log, [], "opening the sheet neither asks nor reads")
        await sync.read()
        XCTAssertEqual(book.log, ["ask"], "a refusal reads nothing")
        XCTAssertEqual(sync.step, .refused)
        XCTAssertNil(sync.problem)
        XCTAssertEqual(server.verbs, ["state"], "only the question at the opening")
        XCTAssertEqual(server.requests.first?.body, Data())
        let again = make(MadeUpBook(.refused))
        await again.open()
        XCTAssertEqual(again.step, .refused, "refused earlier")
        XCTAssertEqual(server.verbs, [])
        XCTAssertTrue(ContactsSheet.allow.contains("System Settings, Privacy & Security, Contacts"))
    }

    func testOneAccountIsReadAndNamedBesideTheButton() async {
        let book = MadeUpBook(.all)
        let sync = make(book)
        await sync.open()
        XCTAssertEqual(sync.account?.label, "iCloud", "named before any contact is read")
        XCTAssertEqual(sync.unread, ["On My Mac", "Work"])
        XCTAssertEqual(book.log, ["accounts"])
        await sync.read()
        XCTAssertEqual(book.log, ["accounts", "accounts", "read account-1"])

        XCTAssertEqual(ContactAccount.chosen([MadeUpBook.work, MadeUpBook.onThisMac]), MadeUpBook.onThisMac, "no iCloud")
        XCTAssertNil(ContactAccount.chosen([MadeUpBook.work]), "never the work account")
        XCTAssertNil(ContactAccount.chosen([MadeUpBook.cloud, .init(id: "b", name: "iCloud", kind: .cardDAV)]), "two: not guessed")
        let only = MadeUpBook(.all, accounts: [MadeUpBook.work])
        let none = make(only)
        await none.read()
        XCTAssertEqual(only.log, ["accounts"])
        XCTAssertNotNil(none.problem)
        XCTAssertEqual(server.verbs, [])
    }

    func testAppleIsAskedForOneAccountWithoutUnifiedCardsAndForNoOtherField() {
        let request = AppleContacts.request(MadeUpBook.cloud)
        XCTAssertFalse(request.unifyResults)
        // Two equal predicates of Contacts do not compare as equal, so its own words are read.
        let predicate = request.predicate.map { String(describing: $0) } ?? ""
        XCTAssertTrue(predicate.contains("InContainer") && predicate.contains("account-1"), predicate)
        XCTAssertEqual(Set(request.keysToFetch.compactMap { $0 as? String }),
                       ["givenName", "familyName", "organizationName", "jobTitle", "emailAddresses", "phoneNumbers"])
        XCTAssertEqual(request.keysToFetch.count, 6)
    }

    func testOnlyTheFieldsOfTheContractLeaveTheAddressBook() throws {
        let card = CNMutableContact()
        card.givenName = "Ada"
        card.familyName = "Lark"
        card.organizationName = "Example"
        card.jobTitle = String(repeating: "é", count: 300)
        card.emailAddresses = [CNLabeledValue(label: "private-label", value: "ada@example.com"),
                               CNLabeledValue(label: nil, value: String(repeating: "x", count: 321) as NSString)]
        card.phoneNumbers = (0..<60).map { CNLabeledValue(label: nil, value: CNPhoneNumber(stringValue: "+1 555 01\($0)")) }
        card.note = "private-note"
        card.nickname = "private-nickname"
        card.birthday = DateComponents(year: 1999, month: 2, day: 3)
        card.imageData = Data("private-image".utf8)
        card.urlAddresses = [CNLabeledValue(label: nil, value: "https://private.example.test")]
        let contact = try XCTUnwrap(AppleContacts.contact(card))
        let data = try JSONEncoder().encode(ContactsBody(contacts: [contact]))
        let body = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: [[String: Any]]])
        let sent = try XCTUnwrap(body["contacts"]?.first)
        XCTAssertEqual(Set(sent.keys), ["id", "name", "addresses", "phones", "organization", "title"])
        XCTAssertEqual(sent["id"] as? String, card.identifier)
        XCTAssertEqual(sent["name"] as? String, "Ada Lark")
        XCTAssertEqual(sent["addresses"] as? [String], ["ada@example.com"], "a cut address would be another one")
        XCTAssertEqual((sent["phones"] as? [String])?.count, 50)
        XCTAssertEqual((sent["title"] as? String)?.unicodeScalars.count, 200)
        XCTAssertFalse(String(decoding: data, as: UTF8.self).contains("private"))
        XCTAssertNil(SyncContact(id: "with space", name: "", addresses: [], phones: [], organization: "", title: ""))
        XCTAssertNil(SyncContact(id: "", name: "", addresses: [], phones: [], organization: "", title: ""))
    }

    func testTheFirstTapOnlyPreviewsAndTheSecondWritesTheSameList() async throws {
        let sync = make(MadeUpBook(.unasked))
        await sync.write()
        XCTAssertEqual(server.verbs, [], "no preview, nothing to write")
        await sync.read()
        XCTAssertEqual(server.verbs, ["preview"], "the first tap writes nothing")
        guard case .preview(let report) = sync.step else { return XCTFail("\(sync.step)") }
        XCTAssertEqual(report.assistant, "izzie")
        XCTAssertEqual(report.rows.map(\.0), ["Contacts read", "New entries", "Entries that change", "Entries that get a name", "Unchanged",
                                              "Not in this account any more; nothing is deleted", "Addresses and numbers left out: not valid",
                                              "Left out: two people for one contact"])
        XCTAssertEqual(report.rows.map(\.1), [2, 1, 1, 0, 0, 1, 3, 2])
        await sync.write()
        XCTAssertEqual(server.verbs, ["preview", "apply"])
        let bodies = try server.requests.map { try XCTUnwrap(JSONSerialization.jsonObject(with: $0.body) as? NSDictionary) }
        XCTAssertEqual(bodies[0].allKeys as? [String], ["contacts"])
        XCTAssertEqual(bodies[1]["contacts"] as? NSArray, bodies[0]["contacts"] as? NSArray)
        XCTAssertEqual(bodies[1]["accept"] as? String, Self.accept)
        XCTAssertEqual(server.requests.map(\.origin), ["http://127.0.0.1:12345", "http://127.0.0.1:12345"])
        guard case .written = sync.step else { return XCTFail("\(sync.step)") }
        XCTAssertEqual(sync.lastRun, "contacts-2")
        await sync.write()
        XCTAssertEqual(server.verbs.count, 2, "one tap writes once")

        server.set("preview", 200, Self.report(new: 0, changed: 0))
        await sync.read()
        await sync.write()
        XCTAssertEqual(server.verbs, ["preview", "apply", "preview"], "nothing to write")
    }

    func testUndoTakesTheLastRunBackAndIsAskedFirst() async throws {
        let sync = make(MadeUpBook(.all))
        await sync.undo()
        XCTAssertEqual(server.verbs, [], "no run is known")
        await sync.read()
        XCTAssertEqual(sync.lastRun, "contacts-1", "the run of an earlier day")
        await sync.undo()
        XCTAssertEqual(server.verbs, ["preview", "undo"])
        XCTAssertEqual(server.requests.last.map { String(decoding: $0.body, as: UTF8.self) }, #"{"run":"contacts-1"}"#)
        guard case .undone(let undone) = sync.step else { return XCTFail("\(sync.step)") }
        XCTAssertEqual(undone.rows.map(\.1), [1, 1, 2])
        XCTAssertNil(sync.lastRun)
        let sheet = try Self.code("Sources/TrustyDesktop/ContactsSheet.swift")
        XCTAssertEqual(sheet.components(separatedBy: "sync.undo()").count, 2)
        XCTAssertTrue(sheet.contains("Button(\"Undo last sync\", role: .destructive) {\n                asking = false\n                Task { await sync.undo() }"))
    }

    func testAnEarlierSyncCanBeUndoneWithoutReadingContacts() async {
        let book = MadeUpBook(.unasked)
        let sync = make(book)
        await sync.open()
        XCTAssertEqual(sync.assistant, "izzie")
        XCTAssertEqual(sync.lastRun, "contacts-1")
        XCTAssertEqual(sync.step, .start)
        XCTAssertFalse(sync.opening)
        XCTAssertNil(sync.problem)
        await sync.undo()
        XCTAssertEqual(server.verbs, ["state", "undo"])
        XCTAssertEqual(server.requests.last.map { String(decoding: $0.body, as: UTF8.self) }, #"{"run":"contacts-1"}"#)
        XCTAssertEqual(book.log, [], "macOS does not ask")

        let unset = make(book, ["state": (409, #"{"error":"x","kind":"not_set"}"#)])
        await unset.open()
        XCTAssertTrue(unset.problem?.contains("No assistant") == true)
        XCTAssertNil(unset.lastRun)
        XCTAssertEqual(book.log, [])
    }

    /// Reads the words in a picture of a window that begins as large as the sheet, and may grow as a sheet may.
    func testTheQuestionFitsIntoTheSheetAsItIsOpen() async throws {
        _ = NSApplication.shared
        let sync = make(MadeUpBook(.all))
        await sync.read()
        let host = NSHostingView(rootView: ContactsSheet(sync: sync, asking: true))
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 560, height: 480), styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .aqua)
        window.contentView = host
        window.alphaValue = 0
        window.orderBack(nil)
        defer { window.orderOut(nil); window.contentView = nil }
        try await Task.sleep(for: .milliseconds(300))
        host.layoutSubtreeIfNeeded()
        let picture = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: picture)
        let reading = VNRecognizeTextRequest()
        reading.usesLanguageCorrection = false
        try VNImageRequestHandler(cgImage: XCTUnwrap(picture.cgImage)).perform([reading])
        let words = (reading.results ?? []).compactMap { $0.topCandidates(1).first?.string }.joined(separator: " ")
        XCTAssertTrue(words.contains("Sync contacts"), "the picture cannot be read: \(words)")
        XCTAssertTrue(words.contains("Undo the last sync?") && words.contains("put back."), "the question is cut off at \(host.frame.size): \(words)")
    }

    func testContactsAreHeldOnlyWhileTheSheetIsOpen() async throws {
        let sync = make(MadeUpBook(.all))
        await sync.read()
        XCTAssertEqual(sync.held, 2)
        await sync.write()
        XCTAssertEqual(sync.held, 0, "written")
        await sync.read()
        sync.close()
        XCTAssertEqual(sync.held, 0, "closed")
        await sync.write()
        await sync.read()
        XCTAssertEqual(server.verbs, ["preview", "apply", "preview"], "nothing after the close")

        let gate = DispatchSemaphore(value: 0), book = MadeUpBook(.all, gate: gate)
        let late = make(book)
        let reading = Task { await late.read() }
        for _ in 0..<100 where book.log.count < 2 { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(book.log.last, "read account-1")
        late.close()
        gate.signal()
        await reading.value
        XCTAssertEqual(late.held, 0, "closed during the read")
        XCTAssertEqual(server.verbs, [])
    }

    func testNoTextOfAContactCanReachALogAFileOrACrash() throws {
        let body = ContactsBody(contacts: [MadeUpBook.ada])
        var dumped = ""
        dump(body, to: &dumped)
        for text in ["\(body)", String(reflecting: body), dumped, "\(MadeUpBook.ada)", String(reflecting: MadeUpBook.ada)] {
            for part in ["Ada", "Lark", "ada@", "555", "Pilot", "id-1"] { XCTAssertFalse(text.contains(part), text) }
        }
        for file in ["AppleContacts", "ContactsSync", "ContactsSheet"] {
            let code = try Self.code("Sources/TrustyDesktop/\(file).swift")
            for word in ["print(", "dump(", "NSLog", "Logger", "os_log", "UserDefaults", "AppStorage", ".write(to", "FileManager", "fatalError",
                         "precondition", "assert", "Timer", "CNContactStoreDidChange"] {
                XCTAssertFalse(code.contains(word), "\(file) has \(word)")
            }
        }
    }

    func testALimitedPermissionIsSaid() async throws {
        let some = make(MadeUpBook(.unasked, answer: .some))
        await some.read()
        XCTAssertTrue(some.limited)
        XCTAssertEqual(server.verbs, ["preview"], "what is shared can still be synced")
        let all = make(MadeUpBook(.all))
        await all.read()
        XCTAssertFalse(all.limited)
        XCTAssertEqual(AppleContacts.access(.authorized), .all)
        XCTAssertEqual(AppleContacts.access(.denied), .refused)
        XCTAssertEqual(AppleContacts.access(.restricted), .refused)
        XCTAssertEqual(AppleContacts.access(.notDetermined), .unasked)
        if let limited = CNAuthorizationStatus(rawValue: 4) { XCTAssertEqual(AppleContacts.access(limited), .some) }
        XCTAssertTrue(try Self.code("Sources/TrustyDesktop/ContactsSheet.swift").contains("if sync.limited { Text(Self.some)"))
    }

    func testARefusalSaysWhyAndDropsTheList() async {
        for (status, answer, part) in [(409, #"{"error":"x","kind":"not_set"}"#, "No assistant"), (409, #"{"error":"x","kind":"taken"}"#, "More than one"),
                                       (403, #"{"error":"x","kind":"not_allowed"}"#, "CTO"), (429, #"{"error":"x","kind":"busy"}"#, "Another sync"),
                                       (404, "", "must be updated"), (504, #"{"error":"x","kind":"timeout"}"#, "too long"), (200, "{}", "did not answer")] {
            let sync = make(MadeUpBook(.all), ["preview": (status, answer)])
            await sync.read()
            XCTAssertEqual(sync.step, .start)
            XCTAssertTrue(sync.problem?.contains(part) == true, "\(status) \(answer): \(sync.problem ?? "nothing")")
            XCTAssertEqual(sync.held, 0)
        }
        let changed = make(MadeUpBook(.all))
        server.set("apply", 409, #"{"error":"x","kind":"changed"}"#)
        await changed.read()
        await changed.write()
        XCTAssertTrue(changed.problem?.contains("Nothing was written") == true)
        XCTAssertEqual(changed.held, 0)
        XCTAssertEqual(changed.lastRun, "contacts-1")
    }

    func testAListTheConsoleWouldRefuseIsNotSent() async {
        let long = String(repeating: "x", count: 320)
        let big = (0..<600).map { SyncContact(id: "id-\($0)", name: "", addresses: Array(repeating: long, count: 50), phones: [], organization: "", title: "")! }
        let lists: [([SyncContact], String)] = [([], "no contacts"), ([MadeUpBook.ada, MadeUpBook.ada], "stands twice"), (big, "too many")]
        for (people, part) in lists {
            let sync = make(MadeUpBook(.all, people: people))
            await sync.read()
            XCTAssertTrue(sync.problem?.contains(part) == true, sync.problem ?? "nothing")
            XCTAssertEqual(server.verbs, [])
            XCTAssertEqual(sync.held, 0)
        }
    }

    /// Reads the sources: what the iPhone and iPad app is built from has no button, permission text or route.
    func testTheIPhoneAndIPadAppHasNoneOfThis() throws {
        let words = ["Sync contacts", "ContactsSync", "ContactsSheet", "AppleContacts", "showingContacts", "NSContactsUsageDescription",
                     "CNContactStore", "\"contacts\", verb", "consoleOrigin"]
        let project = try Self.text("project.yml")
        let shared = project.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { $0.hasPrefix("- Sources/TrustyDesktop/") && $0.hasSuffix(".swift") }.map { String($0.dropFirst(2)) }
        XCTAssertGreaterThan(shared.count, 20)
        XCTAssertTrue(shared.contains("Sources/TrustyDesktop/WorkspaceSettings.swift"))
        let views = try XCTUnwrap(FileManager.default.enumerator(atPath: Self.root.appending(path: "iPhone/Views").path))
            .compactMap { $0 as? String }.filter { $0.hasSuffix(".swift") }.map { "iPhone/Views/" + $0 }
        XCTAssertFalse(views.isEmpty)
        var texts = [("project.yml", project), ("iPhone/Info.plist", try Self.text("iPhone/Info.plist"))]
        texts += try (shared + views).map { ($0, Self.withoutMac(try Self.code($0))) }
        for (name, text) in texts {
            for word in words { XCTAssertFalse(text.contains(word), "\(name) has \(word)") }
        }
        XCTAssertEqual(Self.withoutMac("a\n#if os(macOS)\nb\n#if DEBUG\nc\n#endif\n#else\nd\n#endif\ne"), "a\nd\ne")
        XCTAssertTrue(try Self.text("NativeSession/build-app.sh").contains("<key>NSContactsUsageDescription</key><string>Sync contacts reads"))
    }

    private static let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    private static func text(_ path: String) throws -> String { try String(contentsOf: root.appending(path: path), encoding: .utf8) }
    private static func code(_ path: String) throws -> String {
        try text(path).split(separator: "\n").filter { !$0.drop(while: \.isWhitespace).hasPrefix("//") }.joined(separator: "\n")
    }

    /// The lines that a build for iOS compiles, as far as `#if os(macOS)` and `#if os(iOS)` decide.
    private static func withoutMac(_ code: String) -> String {
        var keep: [Bool] = [], lines: [Substring] = []
        for line in code.split(separator: "\n") {
            let word = line.trimmingCharacters(in: .whitespaces)
            if word.hasPrefix("#if") { keep.append(word != "#if os(macOS)") }
            else if word.hasPrefix("#else"), let last = keep.popLast() { keep.append(!last) }
            else if word.hasPrefix("#endif") { _ = keep.popLast() }
            else if !keep.contains(false) { lines.append(line) }
        }
        return lines.joined(separator: "\n")
    }

    /// Writes `mac-contacts-<state>-<look>.png` into the folder `TA_CONTACTS_PICTURES` names, when it is set.
    func testTheSheetInEachState() async throws {
        _ = NSApplication.shared
        let states: [(String, MadeUpBook, [String])] = [
            ("first", MadeUpBook(.unasked), []), ("known", MadeUpBook(.all), []), ("refused", MadeUpBook(.unasked, answer: .refused), ["read"]),
            ("preview", MadeUpBook(.all), ["read"]), ("limited", MadeUpBook(.some), ["read"]), ("question", MadeUpBook(.all), ["read"]),
            ("written", MadeUpBook(.all), ["read", "write"]), ("undone", MadeUpBook(.all), ["read", "undo"]),
            ("problem", MadeUpBook(.all, accounts: [MadeUpBook.work]), ["read"])
        ]
        for (name, book, taps) in states {
            for dark in [false, true] {
                let sync = make(book)
                for tap in taps { if tap == "read" { await sync.read() } else if tap == "write" { await sync.write() } else { await sync.undo() } }
                let size = CGSize(width: 560, height: 480)
                let host = NSHostingView(rootView: ContactsSheet(sync: sync, asking: name == "question").frame(width: size.width, height: size.height))
                let window = NSWindow(contentRect: CGRect(origin: .zero, size: size), styleMask: [.borderless], backing: .buffered, defer: false)
                window.isReleasedWhenClosed = false
                window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
                window.contentView = host
                window.alphaValue = 0
                window.orderBack(nil)
                defer { window.orderOut(nil); window.contentView = nil }
                try await Task.sleep(for: .milliseconds(300))
                host.layoutSubtreeIfNeeded()
                XCTAssertLessThanOrEqual(host.fittingSize.width, size.width, name)
                let image = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
                host.cacheDisplay(in: host.bounds, to: image)
                guard let folder = ProcessInfo.processInfo.environment["TA_CONTACTS_PICTURES"] else { continue }
                try XCTUnwrap(image.representation(using: .png, properties: [:]))
                    .write(to: URL(fileURLWithPath: folder).appending(path: "mac-contacts-\(name)-\(dark ? "dark" : "light").png"))
            }
        }
    }
}
